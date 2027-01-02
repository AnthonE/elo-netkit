# wtransport, as kept here

This is https://github.com/BiagioFesta/wtransport at commit
`b16674edca87e52969e32d9f969a34e2c4abd1c2` (version 0.7.2), under its own licences
(`LICENSE-MIT`, `LICENSE-APACHE`). The repository's images, README and examples are left out.

One change is ours, in `wtransport/src/driver/mod.rs`: when the driver ends because its owner is
gone (`DriverError::NotConnected`), it closes the QUIC connection. Without it the tasks still
reading a stream's header keep the connection for as long as the peer keeps it alive, so a peer
that opens a stream and writes half a header holds a connection the server already gave up on.
`crates/net/tests/doors.rs` holds it over real sockets. A connection that is closed already is
left as it is: closed again, quinn says of it that we closed it, whoever did, and a player who
left was counted as one the server hung up on (`crates/net/tests/accounted.rs`).

`rustfmt.toml` here is ours too, and says nothing: `cargo fmt --all` comes to a dependency kept by
path, and the source is formatted by the defaults, as upstream has it.

When an upstream release closes the connection there, depend on that release again and delete
this directory.
