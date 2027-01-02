//! A player with no page: the same client over the same line, for load tests and for agents that
//! play.

use std::time::{Duration, Instant};

use netkit_client::Client;
use netkit_room::rules;
use netkit_sim::Game;
use serde_json::{Value, json};
use wtransport::config::IpBindConfig;
use wtransport::tls::Sha256Digest;
use wtransport::{ClientConfig, Connection, Endpoint, RecvStream, SendStream};

/// A seat on a server, held by a program.
pub struct Bot<G: Game> {
    pub client: Client<G>,
    pub seat: usize,
    pub room: String,
    /// What the room says of its salt while it keeps it (`netkit_net::commitment`).
    pub commit: String,
    /// What takes the seat back if the line goes ([`back`](Self::back)), and for how many
    /// seconds the server keeps it: `None` and 0 where seats are not kept.
    pub token: Option<String>,
    pub hold: f64,
    /// The answer to the hello as it came, every byte, with whatever came with it.
    pub answer: String,
    /// Set to keep every byte the server sends from here on, datagrams and words: for a test
    /// of what a seat is sent. Nothing is kept otherwise.
    pub kept: Option<Vec<u8>>,
    /// Set once the server has said it is stopping: in how many seconds.
    pub stopping: Option<u32>,
    /// The server's last word, once it has said it: its code and its reason.
    pub bye: Option<(String, String)>,
    line: Connection,
    /// The stream the hello went on, kept: the server's words come on it.
    said: (SendStream, RecvStream),
    /// What has come on it since the last whole line.
    heard: Vec<u8>,
    began: Instant,
}

impl<G: Game> Bot<G> {
    /// Takes a seat at `host:port`. `cert` is the server's own certificate's hash
    /// (`netkit.json`'s `cert`), or `None` for one a browser would trust.
    pub async fn join(host: &str, port: u16, cert: Option<&str>, room: &str) -> anyhow::Result<Self> {
        let hello = json!({ "rules": format!("{:016x}", rules::<G>()), "room": room });
        Self::hello(host, port, cert, hello).await
    }

    /// Takes back the `seat` in `room` that was this player's, on a new line, with the `token`
    /// they were given when they sat down: the same player in the game, told everything again.
    pub async fn back(
        host: &str,
        port: u16,
        cert: Option<&str>,
        room: &str,
        seat: usize,
        token: &str,
    ) -> anyhow::Result<Self> {
        let rules = format!("{:016x}", rules::<G>());
        Self::hello(host, port, cert, json!({ "rules": rules, "room": room, "seat": seat, "token": token }))
            .await
    }

    async fn hello(host: &str, port: u16, cert: Option<&str>, hello: Value) -> anyhow::Result<Self> {
        crate::install_crypto();
        let pin = cert.map(unhex).transpose()?;
        let build = |bind| -> anyhow::Result<ClientConfig> {
            let c = ClientConfig::builder().with_bind_config(bind);
            let c = match pin {
                Some(hash) => c.with_server_certificate_hashes([Sha256Digest::new(hash)]),
                None => c.with_native_certs(),
            };
            Ok(c.keep_alive_interval(Some(Duration::from_secs(3)))
                .max_idle_timeout(Some(Duration::from_secs(10)))?
                .build())
        };
        let endpoint = match Endpoint::client(build(IpBindConfig::InAddrAnyDual)?) {
            Ok(e) => e,
            Err(_) => Endpoint::client(build(IpBindConfig::InAddrAnyV4)?)?,
        };
        let line = endpoint.connect(format!("https://{host}:{port}{}", crate::endpoint::PATH)).await?;
        let (mut tx, mut rx) = line.open_bi().await?.await?;
        tx.write_all(format!("{hello}\n").as_bytes()).await?;
        let (mut said, mut buf) = (Vec::new(), [0u8; 256]);
        while !said.contains(&b'\n') {
            let Some(n) = rx.read(&mut buf).await? else { break };
            said.extend_from_slice(&buf[..n]);
        }
        // The answer is the first line. More may have come with it (a server that is stopping
        // says so straight after): that is kept for `play` to hear.
        let end = said.iter().position(|b| *b == b'\n').unwrap_or(said.len());
        let answer: Value = serde_json::from_slice(&said[..end])?;
        if let Some(why) = answer["error"].as_str() {
            anyhow::bail!("{why}");
        }
        let seat = answer["seat"].as_u64().ok_or_else(|| anyhow::anyhow!("no seat in {answer}"))? as usize;
        let room = answer["room"].as_str().unwrap_or("").to_string();
        Ok(Self {
            client: Client::new(),
            seat,
            room,
            commit: answer["salt_commit"].as_str().unwrap_or("").to_string(),
            token: answer["token"].as_str().map(str::to_string),
            answer: String::from_utf8_lossy(&said).into_owned(),
            kept: None,
            hold: answer["hold"].as_f64().unwrap_or(0.0),
            stopping: None,
            bye: None,
            line,
            said: (tx, rx),
            heard: said.split_off((end + 1).min(said.len())),
            began: Instant::now(),
        })
    }

    /// Leaves, and says so first, as a page does that goes to play elsewhere: the seat is free
    /// at once, and not kept as it would be for a line that went.
    pub async fn leave(mut self) {
        let said = async {
            self.said.0.write_all(b"{\"leave\":true}\n").await?;
            self.said.0.finish().await
        };
        let _ = tokio::time::timeout(Duration::from_secs(1), said).await;
        self.cut().await;
    }

    /// The line goes with no word, as one that is lost. (Or a page that is closed: the server
    /// cannot tell the two apart, and keeps the seat for either where seats are kept.)
    pub async fn cut(self) {
        self.line.close(0u32.into(), b"");
        // (Its closing is sent by the connection's own task: a moment for that.)
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    /// Seconds on this bot's clock.
    pub fn now(&self) -> f64 {
        self.began.elapsed().as_secs_f64() + 1.0
    }

    /// Plays for `time`, holding what `hold` says each tick. It ends early, with the server's
    /// reason, when the server says goodbye ([`bye`](Self::bye) has it by its code too).
    pub async fn play(
        &mut self,
        time: Duration,
        mut hold: impl FnMut(&Self) -> G::Input,
    ) -> anyhow::Result<()> {
        let end = Instant::now() + time;
        // Each seat begins its frames an eighth of a tick after the one before it, as pages
        // that know nothing of each other do: bots that all began together all sent just after
        // the server's tick, the furthest there is from its next.
        let period = Duration::from_secs_f64(1.0 / f64::from(G::TICK_HZ));
        let first = tokio::time::Instant::now() + period * (self.seat as u32 % 8) / 8;
        let mut frames = tokio::time::interval_at(first, period);
        let (mut buf, mut listening) = ([0u8; 256], true);
        while Instant::now() < end {
            while let Some(at) = self.heard.iter().position(|b| *b == b'\n') {
                let word: Value = serde_json::from_slice(&self.heard[..at]).unwrap_or(Value::Null);
                self.heard.drain(..=at);
                if word["stopping"].is_string() {
                    self.stopping = Some(word["in"].as_u64().unwrap_or(0) as u32);
                }
                if let Some(why) = word["bye"].as_str() {
                    self.bye = Some((word["code"].as_str().unwrap_or("").to_string(), why.to_string()));
                    // Heard: hanging up now spares the server its wait for us.
                    self.line.close(0u32.into(), b"");
                    anyhow::bail!("{why}");
                }
            }
            tokio::select! {
                // What the server says, as a page hears it: on the stream, a line at a time.
                said = self.said.1.read(&mut buf), if listening => match said {
                    Ok(Some(n)) => {
                        self.heard.extend_from_slice(&buf[..n]);
                        if let Some(kept) = &mut self.kept {
                            kept.extend_from_slice(&buf[..n]);
                        }
                    }
                    _ => listening = false,
                },
                d = self.line.receive_datagram() => {
                    let (d, now) = (d?, self.now());
                    if let Some(kept) = &mut self.kept {
                        kept.extend_from_slice(&d);
                    }
                    // Not one of ours, or too late to use: the next will do.
                    let _ = self.client.receive(&d, now);
                }
                _ = frames.tick() => {
                    let (now, held) = (self.now(), hold(self));
                    let mut buf = [0; 1_200];
                    if self.client.update(now, held) && let Some(n) = self.client.packet(now, &mut buf) {
                        let _ = self.line.send_datagram(&buf[..n]);
                    }
                }
            }
        }
        Ok(())
    }
}

fn unhex(s: &str) -> anyhow::Result<[u8; 32]> {
    anyhow::ensure!(s.len() == 64 && s.is_ascii(), "a certificate's hash is 64 hex digits");
    let mut out = [0; 32];
    for (k, b) in out.iter_mut().enumerate() {
        *b = u8::from_str_radix(&s[2 * k..2 * k + 2], 16)?;
    }
    Ok(out)
}
