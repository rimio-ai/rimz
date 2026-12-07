# Installation

RimZ is a single binary for macOS and Linux. This page puts it on your machine with a current Zellij or tmux underneath it, and ends with a clean `rimz doctor`; [set up your machine](./setup.md) takes it from there.

Bring macOS or Linux, Git (RimZ shells out to it for branch and worktree work), and whichever agent CLIs you plan to run. The install script below is the path to take. [Other ways to install](#other-ways-to-install) covers Homebrew, a prebuilt archive, Cargo, and a source build, and the [Docker image](#run-in-docker) is a container with the whole toolchain already in it.

## Install RimZ

```sh
curl -fsSL https://raw.githubusercontent.com/rimio-ai/rimz/main/scripts/install.sh | sh
```

The script detects your platform, downloads the matching release archive, verifies it against the release's `SHA256SUMS`, and installs `rimz` into `/usr/local/bin` when that directory is writable and `~/.local/bin` otherwise. It finishes by printing the installed path and version, the `export PATH=` line to add when the destination is not already on your `PATH`, a note if another `rimz` earlier on `PATH` shadows the new one, and `Next: rimz doctor`.

On macOS it hands a default install to Homebrew whenever `brew` is on the machine, so RimZ upgrades and uninstalls through the package manager you already use. It takes the direct download instead when you set `RIMZ_VERSION` to anything but `latest`, set `RIMZ_INSTALL_DIR`, set `RIMZ_NO_BREW=1`, or already have a `rimz` on `PATH` that Homebrew did not install and does not know about. A Homebrew install that fails falls back to the release download rather than stopping.

`RIMZ_INSTALL_DIR`, `RIMZ_VERSION`, and `RIMZ_NO_BREW` go on the right of the pipe, where `sh` reads them:

```sh
curl -fsSL https://raw.githubusercontent.com/rimio-ai/rimz/main/scripts/install.sh \
  | RIMZ_INSTALL_DIR="$HOME/bin" RIMZ_VERSION=v0.4.1 sh
```

`RIMZ_VERSION` takes any release tag, or `latest-main` for a rolling build of the default branch.

Prebuilt archives cover Linux x86_64 against glibc, and macOS on Apple silicon and Intel. On ARM Linux or musl Linux the script stops and names its replacement, `cargo install --locked rimz`; see [Cargo](#cargo) below.

## Install Zellij or tmux

A RimZ room is one Zellij or tmux session: your agents running in panes, RimZ's sidebar docked down the left. RimZ drives that session rather than shipping its own terminal, so one of these has to be on the machine:

- Zellij 0.44.2 or newer, or
- tmux 3.5 or newer, with 3.6 or newer preferred. On 3.5.x, the soft-newline key support RimZ turns on corrupts multiline text pasted into an agent; 3.6 fixes the paste.

One is enough and both are first-class. RimZ refuses to open or attach to a room on either backend below its minimum and names the upgrade. Unrecognised tmux versions, including development builds such as `next-3.6` or `master`, are refused too: install a release build at or above the minimum, or, for a new room, use `--mux zellij`. `rimz doctor` reports the backend it selected and whether the version clears the minimum, which it labels the floor.

Packaged builds lag. Debian 12 ships tmux 3.3a and Debian 13 ships 3.5a, and most distributions do not package Zellij at all. On macOS, Homebrew's builds of both are current:

```sh
brew install zellij
brew install tmux         # one is enough; keep both to choose per project
```

On Linux, Zellij publishes a prebuilt binary with each release; drop it into your `PATH` (swap `x86_64` for `aarch64` on ARM):

```sh
curl -L https://github.com/zellij-org/zellij/releases/latest/download/zellij-x86_64-unknown-linux-musl.tar.gz \
  | sudo tar -xz -C /usr/local/bin zellij
zellij --version
```

For tmux, try the distribution package first and check what it gives you:

```sh
sudo apt install tmux     # Debian/Ubuntu; dnf and pacman ship it too
tmux -V
```

tmux publishes no prebuilt binaries, so when the packaged one is below the floor, install a current one through Homebrew on Linux or build the release tarball. The first line installs the build dependencies:

```sh
sudo apt install -y build-essential pkg-config libevent-dev libncurses-dev bison
curl -fsSLO https://github.com/tmux/tmux/releases/download/3.7c/tmux-3.7c.tar.gz
tar -xzf tmux-3.7c.tar.gz && cd tmux-3.7c
./configure && make -j"$(nproc)" && sudo make install
```

Nothing needs configuring for RimZ. Every room applies the options agents need on session start and reattach, including the key bindings that turn Shift+Enter and Alt+Enter into soft newlines; your theme, shell, and the rest of your keybinds stay as they are. What the room asserts, and a baseline worth keeping for your own sessions, are both in [Zellij and tmux](./multiplexer.md).

## Install the agent CLIs

RimZ drives the stock agent CLIs and neither bundles nor replaces them. Install the ones you use from their own docs, and RimZ picks them up: `rimz doctor` names the agents it found on this machine and the ones it did not. Built-in adapters cover eighteen agents, Claude Code and Codex first among them; [agent support](../reference/agent-support.md) is the per-agent list of what a card shows and where the gaps are.

Codex needs version 0.163.0 or newer for embedded sessions (`--no-daemon`) and Guardian approval review. RimZ passes `--no-daemon` on every launch, resume and fork to keep each session in its pane, and refuses a known older version with an upgrade message.

## Verify the install

```sh
rimz --version
rimz doctor
```

`rimz doctor` reads the whole machine in one pass: the multiplexer it selected and whether the version clears the floor, the agent CLIs it found and the state of their hooks, the terminal's color depth, and the health of RimZ's own files. A normal run writes nothing to disk and starts, stops, or moves nothing in the room, so run it as often as you like. Every row it can print, and what to do about a `✗`, is in [troubleshooting](./troubleshooting.md#reading-the-report).

Next: [set up your machine](./setup.md), which writes the per-machine config, installs the agent hooks that let the sidebar see your agents, and opens your first room.

## Truecolor terminal and a Nerd Font (optional)

RimZ's `modern` style paints in 24-bit color and draws with Nerd Font icons. The two halves are independent: RimZ probes for them separately, so you can take truecolor without the icons or the other way round, and plain indexed colors with Unicode glyphs read fine at any depth.

Truecolor is on by default in Ghostty, kitty, WezTerm, iTerm2, and Alacritty. The icons need a [Nerd Font](https://www.nerdfonts.com/font-downloads) installed and selected as your terminal font. On macOS, Homebrew installs a terminal and two patched fonts in one pass:

```sh
brew install --cask ghostty
brew install --cask font-cascadia-code-nf font-jetbrains-maple-mono-nf
```

Ghostty and kitty add one thing more. They speak the kitty graphics protocol, which draws context meters, provider budget bars, provider logos, and [sidebar pets](./pets.md) as crisp pixels rather than cell art. In a tmux room that takes tmux 3.6 or newer with `allow-passthrough on`. In a Zellij room (0.45 or newer), context meters, budget bars, and provider logos draw as pixels while sidebar pets stay on cell art.

Select the font in your terminal before [set up your machine](./setup.md) runs its probes; if you have already been through setup, rerun `rimz setup` and pick the color or icons row on its review to run that probe again. The color-depth and glyph settings are in [theming](./theme.md#style-preset).

## Other ways to install

### Homebrew (macOS)

```sh
brew install rimio-ai/rimz/rimz
```

Homebrew adds the `rimio-ai/rimz` tap as part of that command. From then on `rimz update` refreshes formula data and upgrades `rimio-ai/rimz/rimz` for you.

### A prebuilt binary

Every [release](https://github.com/rimio-ai/rimz/releases) ships one archive per platform plus a `SHA256SUMS` file:

| Archive | Platform |
| --- | --- |
| `rimz-x86_64-unknown-linux-gnu.tar.gz` | Linux, x86_64 |
| `rimz-aarch64-apple-darwin.tar.gz` | macOS, Apple silicon |
| `rimz-x86_64-apple-darwin.tar.gz` | macOS, Intel |

Download, verify, and install. This is the Linux form; on macOS swap the archive name and verify with `shasum -a 256 -c --ignore-missing`:

```sh
curl -fsSLO https://github.com/rimio-ai/rimz/releases/latest/download/rimz-x86_64-unknown-linux-gnu.tar.gz
curl -fsSLO https://github.com/rimio-ai/rimz/releases/latest/download/SHA256SUMS
sha256sum -c --ignore-missing SHA256SUMS
tar -xzf rimz-x86_64-unknown-linux-gnu.tar.gz
sudo install -m 0755 rimz-x86_64-unknown-linux-gnu/rimz /usr/local/bin/rimz
```

Two platform caveats. The Linux binary links against a current glibc, so on an ARM Linux machine, or if the binary reports a `GLIBC` version error, use [Cargo](#cargo) instead. On macOS a `curl` download runs as it is, while a browser download picks up Gatekeeper's quarantine attribute, which `xattr -d com.apple.quarantine rimz` clears.

Alongside the tagged releases, the `latest-main` prerelease carries a rolling build of the default branch, for when you want a fix that has not been tagged yet.

### Cargo

```sh
cargo install --locked rimz
```

This builds RimZ from crates.io and works on every supported platform, ARM Linux included. It needs the Rust toolchain (through [rustup](https://rustup.rs)) and a C compiler and linker, plus `make` on Linux, including musl: `build-essential` on Debian and Ubuntu, `build-base` on Alpine, `xcode-select --install` on macOS. The crate ships RimZ's Zellij plugin as a prebuilt WebAssembly artifact, so there is no extra Rust target to add.

### From source

Build from source to work on RimZ itself, or to reach a platform the paths above miss. Beyond a C toolchain and Git it needs Rust through `rustup`:

```sh
# Linux: build tools (Debian/Ubuntu shown; use dnf or pacman equivalents)
sudo apt install -y build-essential pkg-config git

# macOS: Apple's command-line tools
xcode-select --install

# Both: Rust through rustup
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh
. "$HOME/.cargo/env"
```

Then clone and install:

```sh
git clone https://github.com/rimio-ai/rimz.git
cd rimz
cargo xtask install
```

`cargo xtask install` builds the Zellij presence plugin as a WebAssembly artifact, embeds it, builds `rimz`, copies the binary into `~/.cargo/bin`, and prints the installed version and path. [rust-toolchain.toml](../../rust-toolchain.toml) pins the channel, components, and the `wasm32-wasip1` target, and `rustup` applies it on the first build, so no target setup is needed by hand.

To share one build with every user on the machine, `cargo xtask install-system` publishes it to `/usr/local/bin/rimz` instead; run it without a `sudo` prefix, since it builds as you and uses sudo only for that last step, and remove that copy with `sudo rm /usr/local/bin/rimz`. The contributor builds are in [Build, CI, and release](../contributing/build-and-ci.md#contributor-installs), and the gate stack and the rest of the task surface in [Gates and test profiles](../contributing/gates.md).

### Onto a server you SSH into

`rimz remote setup <host>` installs RimZ on the other end of an SSH connection: it detects the host's OS and architecture, verifies the matching release archive there, and puts `rimz` in `~/.local/bin`. Running it again is also how you upgrade that host. The link, the reconnect policy, and what to do from there are in [remote](./remote.md).

## Run in Docker

A plain container leaves you to assemble the tools; the RimZ image includes RimZ, current Zellij and tmux, ttyd, GitHub CLI, Node.js, Claude Code, Codex, Pi, and OpenCode, with reporting hooks installed.

From the repository you want to work on, install the image's host wrapper and start a shell:

```sh
mkdir -p ~/.local/bin
docker run --rm ghcr.io/rimio-ai/rimz wrapper > ~/.local/bin/rimz-docker
chmod +x ~/.local/bin/rimz-docker
export PATH="$HOME/.local/bin:$PATH"
rimz-docker
```

The wrapper runs `docker run --rm` with four pieces of setup:

- It mounts the repository (the main checkout, even when you start from a subdirectory or a linked worktree) and its sibling `<repo>-worktrees` directory at their identical absolute host paths, creating the sibling first, and opens the shell in the directory you started from. Git records absolute worktree paths, so the host editor and host Git can use worktrees created inside the container. A submodule or a `--separate-git-dir` checkout keeps its Git directory elsewhere, so the wrapper mounts that directory at its host path too. Outside a repository it mounts the current directory, and skips the sibling with a warning when its parent is not writable.
- It mounts the named `rimz-home` volume at `/home/rimz`, keeping agent logins, agent state, and RimZ configuration across runs. Bundled tools live outside that volume, so a new image replaces them. Exiting removes the container, not the checkout or volume; `docker volume rm rimz-home` deletes that saved home when no container is using it.
- It passes your Git name and email as author and committer environment variables, without copying host Git configuration. It forwards `TZ`, or detects the zone from the host's timezone files, and forwards `COLORTERM` for truecolor. It sets `TERM=xterm-256color` to a terminal type the image supports.
- It adds `--init` to reap child processes and `-it` only when stdin is a terminal. Only a `web` run publishes a port.

The entrypoint matches the `rimz` user's uid and gid to the checkout's owner, adjusts home ownership when needed, and drops root before starting tools. Files you create belong to your host user rather than a fixed container uid. A root-owned checkout keeps the image's non-root uid instead; running with Docker `--user` as a non-root user skips remapping. Shell and browser starts also refresh reporting hooks, including in a home volume from an older image, and remove the previous image's home-installed Claude, Codex, and OpenCode binaries so they cannot shadow the new tools.

For browser mode, run this on the host:

```sh
rimz-docker web
```

This opens the current checkout's room and publishes `127.0.0.1:8200:8200`, reachable only from the host. RimZ binds to every interface inside the container so port forwarding works. The authenticated writable daemon stays online, and the entrypoint prints the room URL and the `rimz` password via `rimz web token show rimz`, also available in the container log. If you revoked `rimz` while keeping another token, it lists the remaining token names instead and stays running. Stop the run with Ctrl-C.

Codex keeps per-hook trust behind its own UI, so the image leaves that consent to you: run `rimz agents codex` from your own shell and choose **Trust all and continue** in the new pane, or trust through `/hooks` inside Codex. Unattended starts refuse and name the command to ask you to run ([launch checks](../reference/cli/agents.md#the-account-check-at-launch)). A changed hook needs trust again too. The upgrade to RimZ's frozen Codex hooks needs one final **Trust all** per account; subsequent RimZ updates keep that definition unchanged. Until trusted, `rimz doctor` reports the hooks as installed but untrusted.

For direct Docker control, a browser run without the wrapper uses same-path mounts and an explicit Git identity:

```sh
repo="$(pwd -P)"
worktrees="${repo}-worktrees"
mkdir -p "$worktrees"
docker run --rm --init -it \
  -p 127.0.0.1:8200:8200 \
  -v "$repo:$repo" \
  -v "$worktrees:$worktrees" \
  -v rimz-home:/home/rimz \
  -w "$repo" \
  -e TERM=xterm-256color -e COLORTERM \
  -e "GIT_AUTHOR_NAME=$(git config --get user.name)" \
  -e "GIT_AUTHOR_EMAIL=$(git config --get user.email)" \
  ghcr.io/rimio-ai/rimz web
```

With no command the image opens a shell; any command other than `shell`, `web`, or `wrapper` runs directly. Set `RIMZ_DOCKER_IMAGE` to a tagged image such as `ghcr.io/rimio-ai/rimz:<version>` to select it in the wrapper. Bundled agents do not auto-update; upgrade with `docker pull ghcr.io/rimio-ai/rimz` and start a new run.

The default and `debian` tags run Debian 13, `ubuntu` runs Ubuntu 26.04 LTS, and a release carries its own `<version>`, `<version>-debian`, and `<version>-ubuntu` tags. The floating tags rebuild daily against the newest release so the bundled toolchain stays current; pin an image digest when the filesystem has to stay immutable. Both amd64 and arm64 are published.

The uid-1000 `rimz` user has passwordless sudo, so the same image works as a devcontainer base:

```json
{
  "image": "ghcr.io/rimio-ai/rimz",
  "remoteUser": "rimz"
}
```

Use a host install instead when you need an agent CLI the image does not carry, direct access to a multiplexer already running on the host, or native desktop integration.

## Update

One command updates RimZ whichever way you installed it:

```sh
rimz update
```

`update` reads the install path of the binary it is running from and reuses it. A Homebrew install refreshes formula data before upgrading the formula, so stale tap data cannot hide a released build, and a Cargo install reruns `cargo install --locked rimz`. A script or downloaded binary resolves the latest release, verifies the archive against `SHA256SUMS`, requires the extracted binary's `--version` to pass, then atomically replaces the running binary in place. When the binary changes, the new build runs `rimz reload`, so live sidebars, background hook processing, and any refreshing `rimz stats` dashboard move onto it without a pane changing. Outdated language-server brokers retire after their servers stop, without interrupting an index or losing agents' leases.

After that succeeds, `update` brings unpinned packs along with the same permission review as `rimz packs update`, even when RimZ was already current; pinned and linked sources stay put. The [maintenance reference](../reference/cli/maintenance.md#update-rimz) says what holds an update and how to retry.

`--version <TAG>` picks a release instead: an older tag to roll back, or `latest-main` to follow the rolling build. Cargo takes numbered tags only, normalizing a short `v0.4` to `0.4.0`. Homebrew picks its own formula version and refuses the flag, so to hold a machine on one release, install it standalone with the script's `RIMZ_VERSION`. The per-origin table and every refusal message are in the [maintenance reference](../reference/cli/maintenance.md#update-rimz).

## Uninstall

Run this from outside a RimZ room; inside one it refuses and tells you to detach first.

```sh
rimz uninstall --all
```

It prints every root, room, hook, and binary it is about to touch and waits for a `y`. On that confirmation it removes, reporting each one as it goes:

- the RimZ hooks and skill links in each agent's own home,
- the live rooms on both backends and the loop timer,
- the runtime tree and the caches under `~/.rimz`,
- the durable stores and spend history,
- the per-machine config, themes, and trust grants,
- every `rimz` binary it can find.

Four things survive on purpose: your agent library (`agents/`, `subagents/`, `teams/`, `traits/`, `skills/`, `profiles/`), installed `packs/`, `handoffs/`, and the [`notes/`](../reference/cli/notes.md) store; the provider account homes under `~/.rimz/accounts/`, whose credentials belong to the provider; project-local `.rimz/` directories; and RimZ-owned worktrees, which can hold unlanded work. Owned skill links into the library and packs are removed, not their sources. A Homebrew install needs `brew uninstall rimz` as well. Partial removals through `--state`, `--config`, and `--keep-binary`, and the root-by-root table of what each one takes, are in the [maintenance reference](../reference/cli/maintenance.md#uninstall-rimz).

## Troubleshooting

### `GLIBC_x.xx not found` running the prebuilt Linux binary

The release binary links against a current glibc, and an older distribution cannot load it. Install through [Cargo](#cargo) instead, which builds against the glibc you have.

### `can't find crate for core` during a source build

This error during `cargo xtask install` means the compiler Cargo used cannot see the Rust standard library for `wasm32-wasip1`:

```text
error[E0463]: can't find crate for `core`
  = note: the `wasm32-wasip1` target may not be installed
```

Usually a non-rustup Rust is shadowing rustup's on your `PATH`; on macOS, Homebrew's `rust` formula is the common culprit. Check where the tools resolve:

```sh
command -v cargo
command -v rustc
rustup show active-toolchain
```

A healthy setup resolves both under `$HOME/.cargo/bin`, or under rustup's own bin directory. If they point elsewhere, put rustup first and remove the shadowing toolchain, then rerun `cargo xtask install`:

```sh
brew unlink rust        # macOS, if Homebrew's rust formula is installed
hash -r
```

Every symptom after the install, starting with [a multiplexer flagged as too old](./troubleshooting.md#zellij-or-tmux-is-missing-or-too-old), has its fix in the [troubleshooting guide](./troubleshooting.md).
