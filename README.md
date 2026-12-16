# ssh-manager

A personal SSH workbench for you and your AI agents.

[简体中文](README.zh-CN.md)

ssh-manager keeps your servers, logins, credentials and project notes in one place, so an agent can find the right machine and run commands on it without you pasting IPs, ports, usernames or passwords into the chat. It drives the system OpenSSH client; nothing needs to be installed on the servers.

- **Your own host catalog.** Import hosts from `~/.ssh/config` or your Tailscale network, or add them by hand. After import, ssh-manager uses its own catalog and never edits your SSH files.
- **Credentials stay local.** Passwords and key passphrases live in the system keychain (Windows Credential Manager on Windows). Agents use saved logins but never see the secrets.
- **Separate host trust.** ssh-manager keeps its own known_hosts. Imported hosts bring their records from `~/.ssh/known_hosts`, a new server is recorded on its first connection, and connections stop if a server's identity changes.
- **Built for agents.** Every command has JSON output, and a local MCP server exposes the same features. Results report clearly whether a command succeeded, failed, or has an unknown outcome.
- **Context for each host.** Project paths, descriptions and agent notes are saved with each host, so a new session can pick up where the last one left off.

> Status: early development. Verified on macOS and Windows clients against Linux servers. On Linux clients, password storage is not available yet (keys and ssh-agent work). The desktop app is a first preview. CLI messages are currently in Chinese; the app can switch between Chinese and English.

## Install

Requires Rust 1.89+ and OpenSSH (`ssh`, `sftp`, `ssh-keygen`, `ssh-keyscan`).

```sh
scripts/install.sh      # installs ssh-manager and ssh-manager-credentials to ~/.local/bin, and on macOS the app to ~/Applications
ssh-manager doctor
```

On Windows 10 or 11, use the OpenSSH client that comes with Windows (or a newer [Win32-OpenSSH](https://github.com/PowerShell/Win32-OpenSSH) release in `C:\Program Files\OpenSSH`); Git for Windows' `ssh` is not used. Building needs the MSVC build tools that Rust asks for.

```powershell
powershell -ExecutionPolicy Bypass -File scripts\install.ps1   # CLI, credentials helper and app to %LOCALAPPDATA%\Programs\ssh-manager, added to your PATH and Start menu
ssh-manager doctor
```

On Windows the system ssh-agent is the `ssh-agent` service (`Get-Service ssh-agent | Set-Service -StartupType Automatic; Start-Service ssh-agent` in an administrator PowerShell); 1Password's agent uses the same pipe. Private key files need the permissions OpenSSH for Windows asks for: readable only by you, SYSTEM and Administrators.

## Quick start

```sh
# Preview hosts from ~/.ssh/config, then import the ones you want
ssh-manager host import
ssh-manager host import --select web --apply
ssh-manager host import --from tailscale                   # devices in your tailnet

# Or add one by hand
ssh-manager host add web --address example.com --user deploy --key ~/.ssh/id_ed25519

# Optional: pin the server key before the first connection instead of recording it then
ssh-manager trust import web                                # from ~/.ssh/known_hosts
ssh-manager trust accept web --fingerprint 'SHA256:...'     # a fingerprint you verified

# Save a password or key passphrase (prompted, never echoed)
ssh-manager credential set web
ssh-manager credential set web --passphrase

# Use it
ssh-manager check web
ssh-manager connect web            # interactive shell, saved password filled in
ssh-manager exec web -- 'df -h'
ssh-manager upload web ./dist /srv/site --mode contents
ssh-manager download web /var/log/app.log ./app.log
```

Add context so agents know what lives where:

```sh
ssh-manager context describe web 'Personal website'
ssh-manager context project web blog --path /srv/blog --description 'Docker Compose'
ssh-manager exec web --project blog -- 'docker compose ps'
```

Tailscale devices are imported with their MagicDNS name (or Tailscale IP when MagicDNS is off), port 22 and your local user name. Devices running Tailscale SSH bring the host keys Tailscale publishes for them and log in through the tailnet; other devices log in with a password. Phones and TVs are left out.

The import preview shows which options were imported, which were ignored as irrelevant (such as `UseKeychain`), and which need your attention. `Match` blocks are never executed. Hosts with open issues won't run until you fix them and confirm with `host edit NAME --clear-issues`.

Add `--json` to any command for structured output. See `ssh-manager --help` for everything else, including multiple logins per host, jump hosts, custom agent sockets (1Password, Secretive), `history` and `export`/`restore`.

## Desktop app

A Tauri desktop app shares the same catalog as the CLI and MCP server. It shows your hosts with live reachability (a login-free probe every few minutes while the window is open), connection paths, trust and login status, plus an operation history you can filter by caller and host. You can import from `~/.ssh/config` or Tailscale, edit a host's address, user and login method, save passwords, open a host in your terminal (Terminal, Ghostty or iTerm on macOS; the console or Windows Terminal on Windows). Settings cover language, appearance, the default terminal and the agent setup prompt.

`scripts/install.sh` builds the app together with the CLI and installs it as `~/Applications/ssh-manager.app`, so the two always match. Set `SSH_MANAGER_APP_DIR` to install it elsewhere. On Windows, `scripts\install.ps1` installs `ssh-manager-desktop.exe` next to the CLI and adds it to the Start menu; the app needs the WebView2 runtime, which Windows 11 and an up-to-date Windows 10 already have. During development, `cargo run --release -p ssh-manager-desktop` runs it straight from the source tree and uses the installed credentials helper.

## Use with agents

ssh-manager is a local MCP server (stdio only, no network port). Every AI tool registers MCP servers its own way, so let the agent do it: send it the prompt below. The desktop app's Settings page copies the same prompt with your installed path filled in.

```text
Add ssh-manager as one of your MCP servers so you can use the SSH hosts I keep on this Mac.

- Name: ssh-manager
- Transport: stdio (a local process; it opens no network port)
- Command: the absolute path of `ssh-manager` (usually ~/.local/bin/ssh-manager, or %LOCALAPPDATA%\Programs\ssh-manager\ssh-manager.exe on Windows, written out in full)
- Arguments: mcp

Add it the way you support, for the current user rather than one project: your own `mcp add` command or your MCP config file. Do not change anything unrelated to ssh-manager. Tell me if I need to restart you for it to take effect.

Once it is added, call host_list to confirm you can see my hosts. How to use it: https://github.com/sld272/ssh-manager/blob/main/skills/ssh-manager/SKILL.md
```

Tools: `host_list`, `host_show`, `check`, `exec`, `job_start`, `job_status`, `job_cancel`, `upload`, `download`, `history` and `context_note`. Managing credentials and host trust stays in the CLI.

[`skills/ssh-manager/SKILL.md`](skills/ssh-manager/SKILL.md) is a skill that teaches agents the workflow: find the host, read its context, run the command, and interpret the result.

## Good to know

- `exec` runs any shell command with the permissions of that SSH account. For a real read-only boundary, use a restricted server account.
- `result_unknown` means the connection dropped, timed out or was cancelled. The remote command may still be running, so check before retrying anything with side effects. For commands that take long, start a background job instead (`job start`): it keeps running after the connection ends, and `job status` reads its state and output later.
- A background job's output stays in `~/.local/state/ssh-manager/jobs` on the server, readable only by that account; finished jobs older than a week are removed when the next one starts.
- MFA, keyboard-interactive and sudo passwords are never filled in automatically.
- Operation history records the target, time, status and how long connecting took, but not command text, input or output.

## Use as a library

`crates/core` (`ssh-manager-core`) is a standalone Rust library that the CLI and MCP server are built on. Embed it with `Store`, `OpenSsh` and your own `CredentialStore`. See `crates/core/examples/check.rs`.

## License

MIT
