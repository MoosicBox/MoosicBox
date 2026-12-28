# switchy_process

The standard library's child processes, with a deterministic simulator.

Without features this crate is `std::process`: `Command`, `Child`, `Stdio`, `Output`,
`ExitStatus` and the pipes are the standard library's own types. With `simulator` they are types
with the same methods whose processes belong to the current simulation run.

`switchy_async::process` is the asynchronous counterpart, on the same simulated processes.

## What a simulated process is

Simulated processes run in `switchy_pty`'s simulated kernel, next to the processes on its
terminals. A program is a Rust closure registered by name:

```rust,ignore
switchy_pty::simulator::register_program("greet", |process| {
    let _ = process.write(b"hello\n");
    0
});
let output = switchy_process::Command::new("greet").output()?;
assert_eq!(output.stdout, b"hello\n");
```

- **Programs** are found by the last part of the command's path. Starting one that is not
  registered fails with `NotFound`.
- **Pipes** are bounded, as real ones are: a child whose output nobody reads stops.
- **The environment** starts as `switchy_env`'s for the run, less and plus what the command says.
- **Exits** are the personality's: a Unix process killed has a signal and no exit code, a Windows
  one has exit code 1.
- **Zombies**: as with `std`, a child that is dropped without being waited for keeps its process
  id until the run ends, except on Windows.
- **Inherited streams** are the parent's own, if it is a whole simulated program
  (`simulator::run_program`). Those of the program under test end at once when read, and what
  is written to them is kept, for `switchy_pty::simulator::host::inherited_output`.
- **This program's own streams** (`stdin`, `stdout`, `stderr`, `println!` and its kin) and
  `exit` are those of the whole simulated program that uses them.
- **Faults** are the kernel's (`switchy_pty::simulator::Faults`): failed spawns, short
  transfers, processes killed from outside and signals that arrive late.

## What it does not have

These do not exist in the simulator, so code that uses them does not compile against it: raw
handles and descriptors, `pre_exec` and `exec`, and files as standard streams. `uid` and `gid`
change nothing, as simulated processes have no users, and `raw_arg` adds one argument. A working
directory that does not exist is not noticed.
