# lede

Minimalist git commit message generator.

lede reads your **staged** diff, asks an OpenAI-compatible API for a commit
message, enforces the [50/72 rule](https://cbea.ms/git-commit/), and prints the
message to stdout.

## Install

```bash
# Straight from GitHub:
cargo install --locked --git https://github.com/eljpsm/lede

# With Nix:
nix profile add github:eljpsm/lede

# From a clone (installs to ~/.cargo/bin):
make install
```

Prebuilt Linux binaries are on the [releases
page](https://github.com/eljpsm/lede/releases).

## Usage

```sh
# Optional: write the default config and prompt to edit before the first
# run, and check that a key resolves.
lede init

# Create a message for whatever is currently staged.
lede generate

# Create a message with a hint.
lede generate "refactor only, no behavior change"

# Use a specific model.
lede generate -m gpt-5.4-mini

# Commit the message directly.
git commit -m "$(lede generate)"
```

A handy alias for committing directly:

```sh
# Takes a hint too: git ai "refactor only"
git config --global alias.ai '!f() { m=$(lede generate "$@") && git commit -m "$m"; }; f'
```

## Configuration

On supported Unix systems, lede uses `$XDG_CONFIG_HOME/lede`, or
`$HOME/.config/lede` when `XDG_CONFIG_HOME` is unset or relative. Native macOS
locations and Windows are not supported.

On first run lede writes `config.toml` and `prompt.txt` there. Both are yours to
edit. Delete one to get its default back.

```toml
# OpenAI-compatible API base URL (without the trailing /chat/completions).
base_url = "https://api.openai.com/v1"

# Model to request.
model = "gpt-5.4-nano"

[auth]
mode = "bearer"
# Name of the environment variable that holds the API key.
env = "OPENAI_API_KEY"
# Command run when the environment variable is not set.
# command = "pass show openai"
```

The environment variable wins when both sources are set. Leave `env` out to
always run the command. `command` suits a password manager or keyring:
`pass show openai`, `op read op://dev/openai/key`, or
`secret-tool lookup service openai`. It runs through `sh` and may prompt or wait
until interrupted.

For a local model that does not need a key:

```toml
base_url = "http://localhost:11434/v1"
model = "qwen2.5-coder"

[auth]
mode = "none"
```

`--system-prompt FILE` replaces the prompt for one run. To give one project its
own, such as for conventional commits, copy `prompt.txt`, edit the copy, and set
the alias in that project:

```sh
git config alias.ai '!f() { m=$(lede generate --system-prompt ~/.config/lede/conventional.txt "$@") && git commit -m "$m"; }; f'
```

## Behavior

- Only the **staged** diff is sent (`git diff --cached`); lede errors if nothing
  is staged. Stage what you want described, then run it.
- lede holds the reply to the 50/72 rule. An over-long subject gets one retry
  asking the model to shorten (then a word-boundary truncation as a last
  resort), and body lines are hard-wrapped at 72 columns.
- The default prompt asks for a subject only, even when several related files
  changed. It reserves bodies for large changes with distinct concerns, or
  essential context that cannot fit in the subject.
- The message is the only thing printed to stdout; diagnostics go to stderr.
  When a run fails, stdout stays empty and git refuses the empty message. If a
  hook adds text to it, use the alias above, which stops before the commit.
- Diffs larger than 64 KiB are truncated, with the largest files last (the
  full staged file list is always sent, so the model still sees the commit's
  scope).

## Acknowledgements

lede is inspired by [gac by thomwebb](https://github.com/thomwebb/gac).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
