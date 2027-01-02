# wtransport, as kept here

This is https://github.com/BiagioFesta/wtransport at commit
`b16674edca87e52969e32d9f969a34e2c4abd1c2` (version 0.7.2), under its own licences
(`LICENSE-MIT`, `LICENSE-APACHE`). The repository's images and README are left out, and what is
only its own housekeeping (`.github`, `.gitignore`, `.pre-commit-config.yaml`). The examples are
kept: the manifest names them, and without them no cargo command runs in here. With them
upstream's own tests do, `dropping_driver_before_settings_closes_quic_connection` among them,
which is on the lines we changed:

    cd vendor/wtransport && cargo test -p wtransport

(It is a workspace of its own, left out of ours, and writes a `Cargo.lock` of its own that is
not kept.)

One change is ours, in `wtransport/src/driver/mod.rs`: when the driver ends because its owner is
gone (`DriverError::NotConnected`), it closes the QUIC connection. Without it the tasks still
reading a stream's header keep the connection for as long as the peer keeps it alive, so a peer
that opens a stream and writes half a header holds a connection the server already gave up on.
`crates/net/tests/doors.rs` holds it over real sockets. A connection that is closed already is
left as it is: closed again, quinn says of it that we closed it, whoever did, and a player who
left was counted as one the server hung up on (`crates/net/tests/accounted.rs`).

What else the change does: the driver ends that way when the last `Connection` is dropped, so
an application that drops it and goes on holding streams now has those streams cut, where
upstream leaves them open until they are done. The kit never does that: a session owns its
`Connection` to the end and closes it itself, and a bot keeps its line beside its streams.

The lints in `Cargo.toml` here are ours too: `deprecated` is allowed and what upstream denies
only warns. Cargo shows a dependency's warnings and holds it to its own lints when it is kept by
path, which it did not while this was fetched, so upstream's one deprecated call
(`rustls::crypto::ring::default_provider`, `wtransport/src/tls.rs`) was printed on every build,
`cargo play` included, and a later toolchain could have failed the build on a lint of theirs.

`rustfmt.toml` here is ours too, and says nothing: `cargo fmt --all` comes to a dependency kept by
path, and the source is formatted by the defaults, as upstream has it.

When an upstream release closes the connection there, depend on that release again and delete
this directory.
