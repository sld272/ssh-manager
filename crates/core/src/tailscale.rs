//! Devices of the current Tailscale network, read from `tailscale status --json`.
use crate::{importer::*, *};
use chrono::Utc;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::PathBuf,
    process::Command,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Status {
    /// Null while this machine is logged out of Tailscale.
    current_tailnet: Option<Tailnet>,
    /// Null while logged out, like the tailnet.
    peer: Option<BTreeMap<String, Peer>>,
}
#[derive(Deserialize)]
struct Tailnet {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "MagicDNSEnabled")]
    magic_dns: bool,
}
#[derive(Deserialize)]
struct Peer {
    #[serde(rename = "ID")]
    id: String,
    #[serde(rename = "DNSName")]
    dns_name: String,
    #[serde(rename = "OS")]
    os: String,
    #[serde(rename = "TailscaleIPs")]
    ips: Vec<String>,
    /// Present only on devices that run Tailscale SSH, as "ssh-ed25519 AAAA… [comment]" lines.
    #[serde(rename = "sshHostKeys")]
    ssh_host_keys: Option<Vec<String>>,
}

/// An app opened from Finder gets launchd's PATH (/usr/bin:/bin:/usr/sbin:/sbin), which holds neither the
/// Mac app's command-line tool nor Homebrew's; Linux packages install into /usr/bin. The Windows installer
/// puts tailscale.exe in Program Files.
fn program() -> PathBuf {
    let mut places = vec![
        PathBuf::from("/Applications/Tailscale.app/Contents/MacOS/Tailscale"),
        PathBuf::from("/opt/homebrew/bin/tailscale"),
        PathBuf::from("/usr/local/bin/tailscale"),
    ];
    if let Some(dir) = std::env::var_os("ProgramFiles").filter(|_| cfg!(windows)) {
        places.insert(
            0,
            PathBuf::from(dir).join("Tailscale").join("tailscale.exe"),
        );
    }
    places
        .into_iter()
        .find(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("tailscale"))
}

pub fn preview(selected: &[String]) -> Result<ImportPlan> {
    let mut cmd = Command::new(program());
    cmd.args(["status", "--json"]);
    let r = process::run(
        cmd,
        None,
        Duration::from_secs(10),
        Arc::new(AtomicBool::new(false)),
        4 << 20,
        0,
        None,
    )
    // On a machine without Tailscale, none of the candidates exist and spawning "tailscale" fails.
    .map_err(|_| Error::new("tailscale_not_found", "未找到 Tailscale"))?;
    // Exits non-zero when the Tailscale service is not running, such as while the Mac app is quit.
    error::require(
        r.code == Some(0) && r.termination.is_none() && r.stdout.total <= 4 << 20,
        "tailscale_unavailable",
        "无法读取 Tailscale 设备列表，请确认 Tailscale 已打开",
    )?;
    let user = platform::user()?;
    plan(&String::from_utf8_lossy(&r.stdout.bytes), &user, selected)
}

/// Devices log in as `user`, the account OpenSSH would use for them. Devices running Tailscale SSH are
/// authorized by the tailnet and bring their host keys; the others sign in with a password, as an
/// unconfigured OpenSSH host does.
pub fn plan(status: &str, user: &str, selected: &[String]) -> Result<ImportPlan> {
    let status: Status = serde_json::from_str(status)?;
    let tailnet = status
        .current_tailnet
        .ok_or_else(|| Error::new("tailscale_logged_out", "请先登录 Tailscale"))?;
    let mut plan = ImportPlan {
        source: format!("tailscale:{}", tailnet.name),
        hosts: vec![],
        warnings: vec![],
        ignored: vec![],
        skipped: vec![],
        known_hosts: vec![],
    };
    let mut peers: Vec<_> = status.peer.unwrap_or_default().into_values().collect();
    peers.sort_by(|a, b| a.dns_name.cmp(&b.dns_name));
    for peer in peers {
        // Phones and TVs in the tailnet run no SSH server.
        if matches!(peer.os.as_str(), "iOS" | "tvOS" | "android") {
            continue;
        }
        let dns_name = peer.dns_name.trim_end_matches('.');
        let name = dns_name.split('.').next().unwrap_or_default().to_owned();
        if !selected.is_empty() && !selected.contains(&name) {
            continue;
        }
        model::validate_name(&name)?;
        let address = if tailnet.magic_dns {
            dns_name.to_owned()
        } else {
            // A tailnet that disables IPv4 for a device gives it only an IPv6 address.
            peer.ips
                .iter()
                .find(|ip| ip.contains('.'))
                .or(peer.ips.first())
                .cloned()
                .ok_or_else(|| Error::new("invalid_tailscale_status", "设备没有 Tailscale 地址"))?
        };
        let keys = peer.ssh_host_keys.unwrap_or_default();
        let authentication = if keys.is_empty() {
            Authentication::Password {
                credential_ref: None,
            }
        } else {
            Authentication::Agent
        };
        let mut h = Host::new(name.clone(), address, user.to_owned(), 22, authentication);
        let c = &h.connections[0];
        plan.known_hosts.push(KnownHosts {
            host: name.clone(),
            name: trust::known_hosts_name(c),
            files: known_hosts_files("~/.ssh/known_hosts ~/.ssh/known_hosts2")?,
            keys: keys.clone(),
        });
        h.source = Some(ImportSource {
            path: plan.source.clone(),
            alias: name,
            imported_at: Utc::now(),
            snapshot: serde_json::json!({"node_id":peer.id,"dns_name":dns_name,"tailscale_ips":peer.ips,"os":peer.os,"ssh_host_keys":keys}),
        });
        plan.hosts.push(h);
        error::require(
            plan.hosts.len() <= 256,
            "too_many_hosts",
            "单次导入最多支持 256 个主机",
        )?;
    }
    Ok(plan)
}
