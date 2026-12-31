# Contributing

Thanks for being here. Every kind of contribution counts, and you don't need
to write code to make this project better. If you're unsure where to start,
say hi on [Discord](https://discord.gg/tQdv2QTJR5) or email
[patrikduksin@gmail.com](mailto:patrikduksin@gmail.com). I answer everyone.

## Ways to help

- **Report a bug.** Something wrong on the screen, a sensor that won't pair,
  a ride that saved oddly. [Open a bug report](https://github.com/patrikduksin/cycling/issues/new?template=bug.yml).
  A photo of the screen helps a lot.
- **Ask for a feature.** Tell me what you miss on your bike computer, or what
  your old one did better. [Request a feature](https://github.com/patrikduksin/cycling/issues/new?template=feature.yml).
  Small ideas are welcome.
- **Ask for your device.** [Open a device request](https://github.com/patrikduksin/cycling/issues/new?template=new-device.yml)
  with the make and model. If you're up for it, photos of the board and the
  output of plugging it in over USB help us judge whether it can be flashed.
- **Ride and give feedback.** Rough edges you notice on real rides are the
  most valuable thing anyone can send.
- **Write code or docs.** Pick any issue, or one labelled
  [good first issue](https://github.com/patrikduksin/cycling/labels/good%20first%20issue),
  and send a pull request.

AI agents are welcome contributors too. Open issues and pull requests the same
way people do. [AGENTS.md](AGENTS.md) has the rules agents follow in this repo.

## Pull requests

1. For anything bigger than a small fix, open or comment on an issue first so
   we can agree on the idea. This saves you from building something twice.
2. Keep each pull request to one change.
3. Run the checks below and paste the result into the pull request.
4. Say what you tested on a real device, if you have one. "Tested in the
   simulator only" is fine, just say so.

Don't worry about getting everything right. I'll help you get a pull request
over the line.

## Building and testing

Any x86_64 or aarch64 Linux machine with [Nix](https://nixos.org/download)
works, and the repository provides every other tool.
[Set up a machine](docs/dev-setup.md#set-up-a-machine) has the install steps.
Then:

```sh
cargo t                             # the Rust tests your change can affect
cargo ci                            # the PR gate: tests, lints and the firmware build
cargo dev build                     # firmware with the VANA cycling app
```

`cargo dev` alone lists the device operations. You don't need a bike computer to
contribute: the simulator runs the screens and input on your computer. The
[verify skill](.agents/skills/verify/SKILL.md) is how a pull request here is
checked, reviewed and merged.

Before you connect to or flash a device, read the
[C606 guide](.agents/skills/c606/SKILL.md). Always take the backup first, and
only change device firmware through the `cargo dev` operations.

## How the code is laid out

| Path | What it owns |
| --- | --- |
| `packages/firmware/vana` | Cycling features and screens |
| `packages/firmware/c606` | Magene C606 hardware support and research notes |
| `packages/firmware/device-api` | What a device must provide |
| `packages/firmware/shell` | Shared UI policy |
| `packages/firmware/services` | Portable building blocks |
| `packages/dev/simulator` | Runs the firmware on your computer |
| `packages/dev/src/device`, `packages/dev` | `cargo t`, `cargo ci` and `cargo dev` |

More detail lives in [docs/architecture.md](docs/architecture.md).

## Adding a device

New devices are the most exciting contributions this project gets. Each one
lives in `packages/firmware/<device>`:

1. Pick a HAL and runtime that fits the chip.
2. Declare the model once in `packages/firmware/<device>/device.toml`: its build
   (chip, target, package and binary), flash layout, owned ranges, panel and
   buttons. [packages/firmware/c606/device.toml](packages/firmware/c606/device.toml) is the
   example. The build scripts check every manifest and generate the device's
   tables from it; `cargo dev build`, flash and backup read it. List the new
   manifest in `packages/dev/simulator/build-sources`, which a test enforces.
3. Implement the capabilities in `packages/firmware/device-api` that the shell needs:
   display, input, positioning, radios, storage. Keep wiring, drivers, memory
   limits and task startup inside the device folder.
4. Compose those pieces with the shared shell in the device entry point that
   `device.toml` names.
5. Validate it on real hardware and write down what you observed.

Shared code never imports device code or branches on a board name. Start by
opening a device request issue, even if you plan to do all of it yourself.
Figuring out how to flash a device safely is often the hardest part, and it
helps to plan it together.

## Documentation

- [Development machines and remote devices](docs/dev-setup.md)
- [Architecture and repository map](docs/architecture.md)
- [Testing harness](docs/testing-harness.md)
- [Screens and UI](docs/ui.md) and [ride flows](docs/ux-flows.md)
- [Runtime connectivity](docs/runtime-connectivity.md)
- [Ride recording and export](docs/ride-recording.md)
- [MMC volumes: rides, files and terrain](docs/mmc-volumes.md)
- [C606 hardware research](packages/firmware/c606/research)

## Be kind

We're all here because we like riding bikes. Be patient and friendly with
each other, especially with people who are new to firmware or to open source.
