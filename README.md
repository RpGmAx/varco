<p align="center">
  <img src="assets/varco.svg" width="120" alt="Varco's icon: a stone arch on terracotta, with a golden terminal prompt in its opening">
</p>

<h1 align="center">Varco</h1>

<p align="center">
  Let your coding agent work on another PC: one file to open on each side, a key and a
  code to paste, and <code>ssh office-srv</code> just works. Nothing to install, no port
  to open, and it is over when the window closes.
</p>

<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/screenshot-dark.png">
    <img src="assets/screenshot-light.png" width="820" alt="Three windows: the first screen, the connecting PC with the command to reach the other one, and the shared PC with who is connected and the commands run">
  </picture>
</p>

## Why

You look after someone's PC, or a server, through AnyDesk or RustDesk. Your agent (Claude
Code, Codex, Gemini CLI…) would find the problem in two minutes, but it lives in *your*
terminal, and that PC has no SSH, sits behind a router, and is not yours to set up.

Varco is the passage between the two (that is what the word means in Italian). It opens a
temporary SSH access to a PC, meant for an agent: real exit codes, errors kept apart from
output, accents intact, and no password prompt to get stuck on. It works with anything able
to run `ssh`, you included.

## How to use it

1. Open Varco on your PC, choose **Connect to a PC**, then **Copy my key**.
2. Open Varco on the other PC, choose **Share this PC**, then **Allow a PC**, and paste the
   key. This is needed once: the PC is remembered until you revoke it.
3. Copy the **connection code** shown there, and paste it in Varco on your PC.
4. **Copy AI prompt** gives a text for your agent: how to reach the PC, which system and
   shell it has, with which rights, and to ask you before changing anything. Add your
   request, and send.

Or use it yourself:

```bash
ssh office-srv "Get-Volume"     # one command
ssh office-srv                  # a terminal
```

The clipboard of your remote desktop tool is enough to pass the key and the code.

## What it does

- **On the shared PC**, the window shows who is connected, since when, and every command
  run. **Stop sharing**, or closing the window, cuts everything at once, including the
  commands still running and the programs they left in the background. To leave something
  running on purpose, make it a service or a scheduled task. Sharing also stops by itself
  after 2 hours without activity.
- **Run as administrator** gives the commands administrator rights (Windows) or root
  (Linux), after the system's own confirmation.
- **Several PCs** can be connected at once, in both directions.
- **After a network cut**, the connection comes back by itself.
- **When the network blocks Varco**, the window says so instead of showing a code. Some DNS
  filters and firewalls do: allow `*.iroh.link`, port 443.
- In French on a PC in French, in English elsewhere (**Options** to change), and light or
  dark like the system.

Commands run with Windows PowerShell 5.1 on Windows, and with the user's own shell on
Linux and macOS.

## Download

Take the file for each PC from the [Releases](../../releases). They work with one another.

| System | File | Note |
| --- | --- | --- |
| Windows 10, 11, Server 2016 and later | `varco-x86_64.exe` | one file; not signed, so Windows warns: **More info**, then **Run anyway** |
| Linux | `varco-x86_64.AppImage` | make it executable, then open it |
| macOS 11 and later | `varco-macos.dmg` | not notarized: on first launch, allow it in System Settings, Privacy & Security |

The connecting PC needs the `ssh` command, which Windows 10+, macOS and nearly every Linux
already have.

Known limits:

- On Windows Server 2016, commands should work but not the interactive terminal, which that
  version of Windows lacks. I have no such server to check.
- The macOS version goes through the automatic tests only: I have no Mac. It has no
  **Run as administrator**, and a program that detaches itself completely may outlive the
  sharing there.
- No file transfer and no port forwarding: both are refused.

## If someone asked you to open Varco

Varco lets another person run commands on your PC, as remote support tools do.

- Only allow the key of someone you know, who you are in contact with right now. If a
  stranger called you or a web page told you to do this, close the window.
- You see each command as it runs, and closing the window ends the access. When the other
  person opens a terminal, you only see that it is open, not what they type in it.
- The cross next to a name makes Varco forget that PC for good.
- Ask whether an AI service is used: what the commands display is then sent to it.

## Security

- **Two things are needed to get in:** an allowed key, and the current code. The code alone
  opens nothing. It changes each time, and an old one leads nowhere.
- **No port is opened** on the shared PC. On the connecting PC, `ssh` goes through a local
  port that accepts nothing but that PC's key.
- **Encrypted from end to end** with [iroh](https://github.com/n0-computer/iroh). The two
  PCs talk directly when they can, otherwise through iroh's public relays, which see the IP
  addresses but not the content. Nothing is published in a directory.
- **The shared PC's identity is checked**, since the code contains it: no "are you sure you
  want to continue connecting?".

What it writes:

| Where | What |
| --- | --- |
| Varco's folder in the user's configuration | language, remembered PCs, this PC's key |
| `~/.ssh`, connecting PC only | a `varco` folder, and one `Include` line at the top of `config`, after asking; the original is kept as `config.before-varco` |
| Applications menu, AppImage only | an entry and its icon |

On the shared PC, nothing else is written if you tick **Only this time**, and nothing at all
on Windows and macOS.

## Build

Stable Rust (2024 edition).

```bash
cargo run                     # run it
cargo test                    # the tests, which need the ssh command
cargo test -- --ignored       # one more, through the Internet

scripts/package.sh            # the package for this system, in dist/
scripts/package.sh linux      # AppImage (needs appimagetool and rsvg-convert)
scripts/package.sh windows    # .exe: on Windows (Git Bash), or from Linux with mingw-w64
                              #   and `rustup target add x86_64-pc-windows-gnu`
scripts/package.sh macos      # universal .dmg, on a Mac only
scripts/make-icons.sh         # icons again, from assets/varco.svg
```

The `package` workflow tests and builds each package on its own system, at each push to
`main`. Pushing a `v*` tag publishes the packages of that commit as a release, with their
SHA-256 sums.

See also [Ramo](https://github.com/RpGmAx/ramo), a small git tool that goes with coding
agents too.

## Credits

[iroh](https://github.com/n0-computer/iroh) for the tunnel,
[russh](https://github.com/Eugeny/russh) for SSH and [egui](https://github.com/emilk/egui)
for the window. The [Fira Sans](https://github.com/mozilla/Fira) font is under the SIL Open
Font License ([assets/fonts/OFL.txt](assets/fonts/OFL.txt)); the window carries a subset of it,
named Varco Sans since "Fira" is a Reserved Font Name. Varco itself is under the
[MIT licence](LICENSE).
