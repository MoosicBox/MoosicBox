# Switchy local sockets

Connections between processes of one machine: Unix domain sockets and Windows
named pipes, behind one `Listener` and `Stream`, natively or simulated.

A `Name` says which kind: `Name::Path` is a Unix socket's path, `Name::Pipe` a
named pipe's. The `simulator` feature provides both kinds on any host; the
`native` feature provides the host's own.

## The simulator

A simulated socket is an entry of the run's simulated file system
(`switchy_fs`), so what bites real programs bites here too: a server that dies
leaves its socket behind, binding over it fails until someone removes it,
connecting to it is refused, its mode and owner decide who may connect, and
removing or renaming it takes the name away from a live listener.

Named pipes behave as Windows': the name exists while an instance of it does,
one client at a time may take the waiting instance, and the next is told the
pipe is busy until the server has made another.

Buffers are bounded, so a peer that stops reading blocks its writer.
`simulator::set_faults` makes reads and writes short and accepts fail (as a
process out of descriptors sees).

`tests/conformance.rs` runs the same scenarios natively and simulated.
