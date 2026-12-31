//! A player with no page: the same client over the same line, for load tests and for agents that
//! play.

use std::time::{Duration, Instant};

use netkit_client::Client;
use netkit_room::rules;
use netkit_sim::Game;
use serde_json::{Value, json};
use wtransport::config::IpBindConfig;
use wtransport::tls::Sha256Digest;
use wtransport::{ClientConfig, Connection, Endpoint};

/// A seat on a server, held by a program.
pub struct Bot<G: Game> {
    pub client: Client<G>,
    pub seat: usize,
    pub room: String,
    line: Connection,
    began: Instant,
}

impl<G: Game> Bot<G> {
    /// Takes a seat at `host:port`. `cert` is the server's own certificate's hash
    /// (`netkit.json`'s `cert`), or `None` for one a browser would trust.
    pub async fn join(host: &str, port: u16, cert: Option<&str>, room: &str) -> anyhow::Result<Self> {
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
        let hello = json!({ "rules": format!("{:016x}", rules::<G>()), "room": room });
        tx.write_all(format!("{hello}\n").as_bytes()).await?;
        let (mut said, mut buf) = (Vec::new(), [0u8; 256]);
        while !said.contains(&b'\n') {
            let Some(n) = rx.read(&mut buf).await? else { break };
            said.extend_from_slice(&buf[..n]);
        }
        let answer: Value = serde_json::from_slice(&said)?;
        if let Some(why) = answer["error"].as_str() {
            anyhow::bail!("{why}");
        }
        let seat = answer["seat"].as_u64().ok_or_else(|| anyhow::anyhow!("no seat in {answer}"))? as usize;
        let room = answer["room"].as_str().unwrap_or("").to_string();
        Ok(Self { client: Client::new(), seat, room, line, began: Instant::now() })
    }

    /// Seconds on this bot's clock.
    pub fn now(&self) -> f64 {
        self.began.elapsed().as_secs_f64() + 1.0
    }

    /// Plays for `time`, holding what `hold` says each tick.
    pub async fn play(
        &mut self,
        time: Duration,
        mut hold: impl FnMut(&Self) -> G::Input,
    ) -> anyhow::Result<()> {
        let end = Instant::now() + time;
        let mut frames = tokio::time::interval(Duration::from_secs_f64(1.0 / f64::from(G::TICK_HZ)));
        while Instant::now() < end {
            tokio::select! {
                d = self.line.receive_datagram() => {
                    let now = self.now();
                    // Not one of ours, or too late to use: the next will do.
                    let _ = self.client.receive(&d?, now);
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
