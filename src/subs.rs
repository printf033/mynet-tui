use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct SubNode {
    pub name: String,
    pub kind: String,
    pub server: String,
    pub port: u16,
    pub latency_ms: Option<i64>,
}

#[derive(Debug, Clone)]
pub struct SubGroup {
    pub name: String,
    pub source_file: String,
    pub nodes: Vec<SubNode>,
}

pub fn load_local_groups() -> Vec<SubGroup> {
    let local_dir = Path::new("local");
    if !local_dir.exists() {
        return Vec::new();
    }

    // Map group_name -> (timestamp, file_name, path)
    let mut latest_files: BTreeMap<String, (u64, String, std::path::PathBuf)> = BTreeMap::new();

    if let Ok(entries) = std::fs::read_dir(local_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(fname) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            if fname == "throne_groups.json" || fname == "agent.lua" {
                continue;
            }
            let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("");
            if !matches!(ext, "json" | "yaml" | "yml" | "txt") {
                continue;
            }

            let (group_name, ts) = parse_sub_filename(fname);
            let replace = match latest_files.get(&group_name) {
                Some((old_ts, _, _)) => ts >= *old_ts,
                None => true,
            };
            if replace {
                latest_files.insert(group_name, (ts, fname.to_string(), path));
            }
        }
    }

    let mut groups = Vec::new();
    for (group_name, (_, fname, path)) in latest_files {
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        let nodes = parse_subscription(&content);
        groups.push(SubGroup {
            name: group_name,
            source_file: fname,
            nodes,
        });
    }

    // Also include unpulled groups from throne_groups.json
    let throne_path = local_dir.join("throne_groups.json");
    if let Ok(raw) = std::fs::read_to_string(&throne_path)
        && let Ok(arr) = serde_json::from_str::<Vec<serde_json::Value>>(&raw)
    {
        for g in arr {
            let name = g["name"].as_str().unwrap_or("sub").to_string();
            let safe: String = name
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            if !groups
                .iter()
                .any(|existing| existing.name == safe || existing.name == name)
            {
                groups.push(SubGroup {
                    name,
                    source_file: "(not pulled yet)".to_string(),
                    nodes: Vec::new(),
                });
            }
        }
    }

    groups
}

fn parse_sub_filename(fname: &str) -> (String, u64) {
    let stem = fname.rsplit_once('.').map(|(s, _)| s).unwrap_or(fname);
    if let Some(rest) = stem.strip_prefix("sub_")
        && let Some((name, ts_str)) = rest.rsplit_once('_')
        && let Ok(ts) = ts_str.parse::<u64>()
    {
        return (name.to_string(), ts);
    }
    (stem.to_string(), 0)
}

fn parse_subscription(content: &str) -> Vec<SubNode> {
    let trimmed = content.trim_start();
    if trimmed.starts_with('{') {
        return parse_singbox_json(trimmed);
    }
    if content.contains("proxies:") {
        return parse_clash_yaml(content);
    }
    parse_uri_lines(content)
}

fn parse_singbox_json(raw: &str) -> Vec<SubNode> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(raw) else {
        return Vec::new();
    };
    let Some(outbounds) = val["outbounds"].as_array() else {
        return Vec::new();
    };
    let mut nodes = Vec::new();
    for ob in outbounds {
        let kind = ob["type"].as_str().unwrap_or("");
        if matches!(
            kind,
            "" | "direct" | "block" | "dns" | "selector" | "urltest"
        ) {
            continue;
        }
        let name = ob["tag"].as_str().unwrap_or("unnamed").to_string();
        let server = ob["server"].as_str().unwrap_or("-").to_string();
        let port = ob["server_port"].as_u64().unwrap_or(0) as u16;
        nodes.push(SubNode {
            name,
            kind: kind.to_string(),
            server,
            port,
            latency_ms: None,
        });
    }
    nodes
}

fn parse_clash_yaml(raw: &str) -> Vec<SubNode> {
    let mut nodes = Vec::new();
    let mut in_proxies = false;
    let mut cur_name: Option<String> = None;
    let mut cur_type: Option<String> = None;
    let mut cur_server: Option<String> = None;
    let mut cur_port: Option<u16> = None;

    let flush = |nodes: &mut Vec<SubNode>,
                 name: &mut Option<String>,
                 kind: &mut Option<String>,
                 server: &mut Option<String>,
                 port: &mut Option<u16>| {
        if let Some(n) = name.take() {
            nodes.push(SubNode {
                name: n,
                kind: kind.take().unwrap_or_else(|| "unknown".to_string()),
                server: server.take().unwrap_or_else(|| "-".to_string()),
                port: port.take().unwrap_or(0),
                latency_ms: None,
            });
        } else {
            *kind = None;
            *server = None;
            *port = None;
        }
    };

    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with('#') {
            continue;
        }
        if t == "proxies:" {
            in_proxies = true;
            continue;
        }
        if in_proxies && !line.starts_with(' ') && !line.starts_with('-') {
            flush(
                &mut nodes,
                &mut cur_name,
                &mut cur_type,
                &mut cur_server,
                &mut cur_port,
            );
            break;
        }
        if !in_proxies {
            continue;
        }

        if t.starts_with("- {") && t.ends_with('}') {
            flush(
                &mut nodes,
                &mut cur_name,
                &mut cur_type,
                &mut cur_server,
                &mut cur_port,
            );
            let inner = &t[3..t.len() - 1];
            let mut n = None;
            let mut k = None;
            let mut s = None;
            let mut p = None;
            for part in inner.split(',') {
                if let Some((key, val)) = part.split_once(':') {
                    let key = key.trim();
                    let val = val.trim().trim_matches('"').trim_matches('\'');
                    match key {
                        "name" => n = Some(val.to_string()),
                        "type" => k = Some(val.to_string()),
                        "server" => s = Some(val.to_string()),
                        "port" => p = val.parse::<u16>().ok(),
                        _ => {}
                    }
                }
            }
            if let Some(name) = n {
                nodes.push(SubNode {
                    name,
                    kind: k.unwrap_or_else(|| "unknown".to_string()),
                    server: s.unwrap_or_else(|| "-".to_string()),
                    port: p.unwrap_or(0),
                    latency_ms: None,
                });
            }
            continue;
        }

        if let Some(rest) = t.strip_prefix("- ") {
            flush(
                &mut nodes,
                &mut cur_name,
                &mut cur_type,
                &mut cur_server,
                &mut cur_port,
            );
            if let Some((k, v)) = rest.split_once(':') {
                let v = v.trim().trim_matches('"').trim_matches('\'');
                match k.trim() {
                    "name" => cur_name = Some(v.to_string()),
                    "type" => cur_type = Some(v.to_string()),
                    "server" => cur_server = Some(v.to_string()),
                    "port" => cur_port = v.parse::<u16>().ok(),
                    _ => {}
                }
            }
        } else if let Some((k, v)) = t.split_once(':') {
            let v = v.trim().trim_matches('"').trim_matches('\'');
            match k.trim() {
                "name" => cur_name = Some(v.to_string()),
                "type" => cur_type = Some(v.to_string()),
                "server" => cur_server = Some(v.to_string()),
                "port" => cur_port = v.parse::<u16>().ok(),
                _ => {}
            }
        }
    }
    flush(
        &mut nodes,
        &mut cur_name,
        &mut cur_type,
        &mut cur_server,
        &mut cur_port,
    );
    nodes
}

fn parse_uri_lines(raw: &str) -> Vec<SubNode> {
    let mut nodes = Vec::new();
    for line in raw.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let Some((scheme, rest)) = t.split_once("://") else {
            continue;
        };
        let (main_part, remark) = rest.split_once('#').unwrap_or((rest, ""));
        let name = if remark.is_empty() {
            format!("{scheme}-node")
        } else {
            percent_decode_simple(remark)
        };
        let host_port = main_part
            .split('@')
            .next_back()
            .unwrap_or(main_part)
            .split(['?', '/'])
            .next()
            .unwrap_or("");
        let (server, port) = if let Some((h, p)) = host_port.rsplit_once(':') {
            (h.to_string(), p.parse::<u16>().unwrap_or(0))
        } else {
            (host_port.to_string(), 0)
        };
        nodes.push(SubNode {
            name,
            kind: scheme.to_string(),
            server,
            port,
            latency_ms: None,
        });
    }
    nodes
}

fn percent_decode_simple(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

pub async fn tcp_ping(server: &str, port: u16) -> i64 {
    if server.is_empty() || server == "-" || port == 0 {
        return -1;
    }
    let start = std::time::Instant::now();
    match tokio::time::timeout(
        std::time::Duration::from_secs(3),
        tokio::net::TcpStream::connect((server, port)),
    )
    .await
    {
        Ok(Ok(_)) => start.elapsed().as_millis() as i64,
        _ => -1,
    }
}

pub fn is_udp_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "hysteria2" | "hy2" | "hysteria" | "tuic" | "wireguard" | "wg" | "quic"
    )
}

pub fn is_quic_kind(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "hysteria2" | "hy2" | "hysteria" | "tuic" | "quic"
    )
}

pub async fn probe_node(kind: &str, server: &str, port: u16) -> i64 {
    if !is_udp_kind(kind) {
        return tcp_ping(server, port).await;
    }
    if server.is_empty() || server == "-" || port == 0 {
        return -1;
    }
    let Ok(sock) = tokio::net::UdpSocket::bind("0.0.0.0:0").await else {
        return -1;
    };
    if sock.connect((server, port)).await.is_err() {
        return -1;
    }

    let pkt = if is_quic_kind(kind) {
        // QUIC Long Header with unsupported version (0x1a2a3a4a) padded to 1200 bytes
        // triggers an immediate Version Negotiation reply from QUIC/Hysteria2/TUIC servers.
        let mut buf = vec![0u8; 1200];
        buf[0] = 0xc0;
        buf[1..5].copy_from_slice(&[0x1a, 0x2a, 0x3a, 0x4a]);
        buf[5] = 0x08;
        buf[6..14].copy_from_slice(&[0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08]);
        buf[14] = 0x00;
        buf
    } else {
        vec![0u8; 1]
    };

    let start = std::time::Instant::now();
    if sock.send(&pkt).await.is_err() {
        return -1;
    }
    let mut recv_buf = [0u8; 256];
    match tokio::time::timeout(
        std::time::Duration::from_millis(400),
        sock.recv(&mut recv_buf),
    )
    .await
    {
        Ok(Ok(_)) => start.elapsed().as_millis() as i64,
        Ok(Err(e)) if e.kind() == std::io::ErrorKind::ConnectionRefused => -1,
        _ => -2, // No ICMP unreachable -> UDP endpoint reachable, RTT unknown
    }
}
