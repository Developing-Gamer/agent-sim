# Contributing

agent-sim is early. Issues with a clear reproduction, benchmark results from new machine types and small focused pull
requests are all welcome.

## Building

```sh
cargo build
cargo test
cargo clippy --all-targets -- -D warnings
cargo fmt --all
```

Running a phone needs an x86-64 Linux machine. See [docs/ROADMAP.md](docs/ROADMAP.md) for where the project is going.

## Changes

- One logical change per pull request, with a description that says why.
- Commit subjects in the imperative, under 72 characters ("Add touch latency benchmark", not "added stuff").
- Performance changes include benchmark numbers from before and after, and the machine they ran on: `bench/run` for the
  phone (boot, launches, scrolling, memory), `bench/latency --compare old=PATH --bin new=PATH` for the command line and
  the MCP server (two builds taking turns on one phone), `bench/mach-ping/run` for Darling's server (what a Mach call
  costs).
- After a change to Darling's server or to `patches/x86sim/libsystem-kernel`, run `bench/mach-queues/run`: it tests the
  message queues that a phone's programs share with the server.
- Changes to x86Sim's own code go in [patches/x86sim](patches/x86sim), under x86Sim's license (GPL-3.0-or-later).

## License

By contributing you agree that your contributions are licensed under [Apache-2.0](LICENSE).
