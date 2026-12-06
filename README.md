# tidepool

A multi-project agent orchestrator. You chat with it, and it spins up sandboxed workers that pick up issues, open PRs, and ask you when they're stuck.

It has a Rust core, uses [Sandcastle](https://github.com/tr3mulant/sandcastle-factory) workers, runs Docker sandboxes locally or remotely, and takes pluggable LLM backends and skill packs.

> Status: alpha. `tidepoold` serves one page: pick a Target Repo, type a message, and it becomes a `ready-for-agent` issue that one Captain (a sandcastle-factory run) works on while you watch its log.

## Requirements

- Run `tidepoold` as **your own user**, not root. Captains run under it, and so do the issues it creates.
- That user is in the **`docker` group** (`docker info` works without sudo).
- **`node`** is on the daemon's `PATH`.
- **`gh`** logged in for that user, ideally with a narrow token (see [GitHub access](#github-access)). Issues are created under your account.
- A **sandcastle-factory** checkout at or after [`d05f2e1`](https://github.com/tr3mulant/sandcastle-factory/commit/d05f2e1358c6d84c9caec58061855127992ee40c) ([Frontend Protocol v1](https://github.com/tr3mulant/sandcastle-factory/blob/main/docs/frontend-protocol.md), or later within major 1), with `npm ci` run and its `.env` filled in. A factory on another major is refused: each Task checks the factory's `version` line and fails, naming both majors. Updating the factory is a manual step; do it while no Tasks run. tidepool starts Captains with `tsx … src/main.ts`, not `npm run work`, on purpose: skipping `work.sh` keeps the factory from updating itself (possibly to a new major) while Tasks run.

On start, `tidepoold` checks all of this: the factory dir, `<factory>/node_modules/.bin/tsx`, `<factory>/.env`, `node` on `PATH`, `gh auth status`, `docker info`. If anything fails, it exits non-zero and names what's missing.

### GitHub access

tidepool keeps no credentials of its own: the daemon runs `gh` as you. A plain `gh auth login` grants `repo` scope over every repository you can reach, which is far more than the daemon uses. It only ever:

- creates issues in your Target Repos (`gh issue create`);
- on a failed or canceled Task, reads an issue's labels and assignees, lists open PRs from `agent/issue-<n>`, then unassigns, relabels and comments (`gh issue view|edit|comment`, `gh pr list`).

So give it a [fine-grained personal access token](https://github.com/settings/personal-access-tokens/new) instead:

- **Repository access:** only the repos listed in `tidepool.toml`.
- **Permissions:** Issues: read and write; Pull requests: read (Metadata: read is added automatically).

```sh
gh auth login --with-token < token.txt && rm token.txt
gh auth status
```

`gh` stores the token in the system keyring, or in `~/.config/gh/hosts.yml` (mode 0600) when there's no keyring, as on most headless machines. Add a repo to `tidepool.toml` → add it to the token too, or its first Task fails at `gh issue create` (a 502 on the page).

## Build

```sh
./build.sh   # npm ci + vite build in web/, then cargo build --release
```

The page is embedded in the binary: `target/release/tidepoold`.

## Configure

`tidepool.toml` holds the factory path, the Target Repos and, optionally, where to listen. It's read once at startup, so edits need a restart. Unknown keys are an error.

```toml
factory = "/home/you/src/sandcastle-factory"
repos = ["you/widgets", "you/gadgets"]
# Optional; same as the flags of the same name (see Run). Flags win.
# url = "https://agent.tail1234.ts.net"   # where your browser reaches it; see Where to run it
# listen = "0.0.0.0:7323"
# allow_plaintext = true
```

Each Target Repo needs a `ready-for-agent` label, or creating the issue fails and the page shows gh's error.

## Run

```sh
tidepoold [--config ./tidepool.toml] [--data ./.tidepool/] [--listen 127.0.0.1:7323] [--allow-plaintext] [--url URL]
```

| Flag | Default | |
|---|---|---|
| `--config` | `./tidepool.toml` | a missing file is an error |
| `--data` | `./.tidepool/` | created `0700`; holds `tidepool.db`, `token`, `lock`. One daemon per data dir. |
| `--listen` | `listen` in `tidepool.toml`, else `127.0.0.1:7323` | loopback only (`127.0.0.1`, `::1`, …) unless plaintext is allowed; a bare IP uses port 7323 |
| `--allow-plaintext` | `allow_plaintext` in `tidepool.toml`, else off | lets the listen address be any address, e.g. `0.0.0.0:7323`; see [Where to run it](#where-to-run-it) |
| `--url` | `url` in `tidepool.toml`, else none | base URL your browser reaches the daemon at (`http://` or `https://`); the printed login link is built from it |

A flag overrides the file's key. `--allow-plaintext` turns plaintext on even if the file says `allow_plaintext = false`; there's no flag to turn it off, so to go back to loopback-only, remove the key (or pass a loopback `--listen`).

Each time it starts, it prints a login link with the setup token: from `url` if set, otherwise one per address that reaches the daemon (`http://127.0.0.1:7323/login?token=…`; for `0.0.0.0` / `::`, each interface address except container/VM bridges, plus loopback). Open it once per device. To log every device out, delete `<data>/token` and restart.

### systemd user unit

A user unit doesn't get your shell's `PATH`, so a mise/nvm-managed `node` won't be found unless you set it. Example `~/.config/systemd/user/tidepoold.service`:

```ini
[Unit]
Description=tidepool daemon
After=network-online.target docker.service

[Service]
WorkingDirectory=%h/tidepool
ExecStart=%h/tidepool/target/release/tidepoold
# Include the dir holding node (e.g. from `dirname $(mise which node)`), gh and docker.
Environment=PATH=%h/.local/share/mise/installs/node/24/bin:/usr/local/bin:/usr/bin:/bin
Restart=on-failure

[Install]
WantedBy=default.target
```

`WorkingDirectory=` holds `tidepool.toml` and `.tidepool/`. Then:

```sh
systemctl --user daemon-reload
systemctl --user enable --now tidepoold
loginctl enable-linger "$USER"   # keep it running while you're logged out
journalctl --user -u tidepoold   # the login URL is printed here
```

## Where to run it

The daemon has no TLS and by default listens only on loopback. Three setups are supported:

### 1. On the machine you browse from

Defaults. Click the printed link.

### 2. On a remote machine, over SSH

Forward the port in `~/.ssh/config` on the machine you browse from:

```
Host tidepool-box
  HostName 192.168.30.156
  User ubuntu
  LocalForward 7323 127.0.0.1:7323
```

`ssh tidepool-box`, run `tidepoold` there, and click the printed `http://127.0.0.1:7323/login?token=…` link on your machine: the tunnel makes it the same address. (One-off: `ssh -N -L 7323:127.0.0.1:7323 <host>`.)

### 3. On a remote machine, over Tailscale

No SSH config, no router rules, works the same for a home VM or a VPS, and gives a browser-trusted HTTPS URL. With [Tailscale](https://tailscale.com) on both machines, on the daemon's machine:

```sh
tailscale serve --bg http://127.0.0.1:7323
```

and in its `tidepool.toml`, the URL `tailscale serve` printed, so the login link points there:

```toml
url = "https://<machine>.<tailnet>.ts.net"
```

Any HTTPS reverse proxy works the same way: set `url` to its address. Have it send `X-Forwarded-Proto: https` so the session cookie gets `Secure`.

Docker isn't supported in the alpha.

### Plaintext on a trusted LAN

To skip the tunnel on a network you trust, allow plaintext:

```toml
listen = "0.0.0.0:7323"
allow_plaintext = true
```

and open one of the printed LAN links. A non-loopback address without plaintext allowed is refused at startup. Traffic is plain HTTP: anyone who sniffs the login link or session cookie on that network can create issues as you and start Captains. Firewalls between subnets often drop the port; SSH or Tailscale avoid that.

## License

[MIT](LICENSE)
