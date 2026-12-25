//! Pure parser for OpenSSH client configuration (`~/.ssh/config`).
//!
//! Extracts concrete host aliases (skipping wildcards like `*` or `*.corp`)
//! along with `HostName`, `User`, `Port`, `IdentityFile` and `ProxyJump`, and
//! resolves `Include` directives relative to the parent directory.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// One concrete SSH host entry discovered from `~/.ssh/config`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshHostEntry {
    /// Alias from the `Host` directive (e.g. `prod-web`).
    pub alias: String,
    /// Resolved host name (`HostName`, or `alias` when omitted).
    pub hostname: String,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<String>,
    pub proxy_jump: Option<String>,
}

/// Parse `~/.ssh/config` for the current user, returning an empty list if the
/// file does not exist or cannot be read.
pub fn discover_default_ssh_hosts() -> Vec<SshHostEntry> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let path = home.join(".ssh/config");
    parse_ssh_config_file(&path, &home)
}

/// Parse an SSH config file on disk, following `Include` directives while
/// guarding against include cycles.
pub fn parse_ssh_config_file(path: &Path, home: &Path) -> Vec<SshHostEntry> {
    let mut visited = HashSet::new();
    let mut out = Vec::new();
    parse_file_recursive(path, home, &mut visited, &mut out);
    // Deduplicate by alias keeping first match (OpenSSH first-match wins).
    let mut seen = HashSet::new();
    out.retain(|entry| seen.insert(entry.alias.clone()));
    out
}

fn parse_file_recursive(
    path: &Path,
    home: &Path,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<SshHostEntry>,
) {
    let canonical = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    if !visited.insert(canonical) {
        return;
    }
    let Ok(content) = std::fs::read_to_string(path) else {
        return;
    };
    let base_dir = path.parent().unwrap_or(home);
    let (entries, includes) = parse_ssh_config_str(&content, home);
    out.extend(entries);
    for pattern in includes {
        for inc_path in resolve_include_paths(&pattern, base_dir, home) {
            parse_file_recursive(&inc_path, home, visited, out);
        }
    }
}

/// Parse raw SSH config text into host entries plus any `Include` patterns.
pub fn parse_ssh_config_str(content: &str, home: &Path) -> (Vec<SshHostEntry>, Vec<String>) {
    #[derive(Default)]
    struct Block {
        aliases: Vec<String>,
        hostname: Option<String>,
        user: Option<String>,
        port: Option<u16>,
        identity_file: Option<String>,
        proxy_jump: Option<String>,
    }

    let mut entries = Vec::new();
    let mut includes = Vec::new();
    let mut current: Option<Block> = None;

    let flush = |block: Option<Block>, out: &mut Vec<SshHostEntry>| {
        let Some(block) = block else {
            return;
        };
        for alias in block.aliases {
            if is_wildcard_pattern(&alias) || alias.starts_with('!') {
                continue;
            }
            out.push(SshHostEntry {
                hostname: block.hostname.clone().unwrap_or_else(|| alias.clone()),
                alias,
                user: block.user.clone(),
                port: block.port,
                identity_file: block.identity_file.clone(),
                proxy_jump: block.proxy_jump.clone(),
            });
        }
    };

    for raw_line in content.lines() {
        let line = strip_comment(raw_line).trim();
        if line.is_empty() {
            continue;
        }
        let Some((key, value)) = split_directive(line) else {
            continue;
        };
        let key_lower = key.to_ascii_lowercase();
        match key_lower.as_str() {
            "include" => {
                for token in value.split_whitespace() {
                    includes.push(unquote(token).to_string());
                }
            }
            "host" => {
                flush(current.take(), &mut entries);
                let aliases: Vec<String> = value
                    .split_whitespace()
                    .map(|s| unquote(s).to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                current = Some(Block {
                    aliases,
                    ..Default::default()
                });
            }
            "match" => {
                // Stop collecting into the previous Host block on `Match`.
                flush(current.take(), &mut entries);
            }
            _ => {
                let Some(block) = current.as_mut() else {
                    continue;
                };
                let val = unquote(value);
                match key_lower.as_str() {
                    "hostname" if block.hostname.is_none() => {
                        block.hostname = Some(val.to_string());
                    }
                    "user" if block.user.is_none() => {
                        block.user = Some(val.to_string());
                    }
                    "port" if block.port.is_none() => {
                        if let Ok(port) = val.parse::<u16>()
                            && port > 0
                        {
                            block.port = Some(port);
                        }
                    }
                    "identityfile" if block.identity_file.is_none() => {
                        block.identity_file = Some(expand_tilde(val, home));
                    }
                    "proxyjump"
                        if block.proxy_jump.is_none() && !val.eq_ignore_ascii_case("none") =>
                    {
                        block.proxy_jump = Some(val.to_string());
                    }
                    _ => {}
                }
            }
        }
    }
    flush(current, &mut entries);
    (entries, includes)
}

fn strip_comment(line: &str) -> &str {
    let mut in_quotes = false;
    for (idx, ch) in line.char_indices() {
        match ch {
            '"' => in_quotes = !in_quotes,
            '#' if !in_quotes => return &line[..idx],
            _ => {}
        }
    }
    line
}

fn split_directive(line: &str) -> Option<(&str, &str)> {
    // OpenSSH allows `Key Value` or `Key=Value` (with optional whitespace around `=`).
    let idx = line.find(|c: char| c.is_whitespace() || c == '=')?;
    let key = line[..idx].trim();
    let rest = line[idx..].trim_start();
    let value = rest.strip_prefix('=').unwrap_or(rest).trim();
    if key.is_empty() || value.is_empty() {
        return None;
    }
    Some((key, value))
}

fn unquote(s: &str) -> &str {
    s.strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .unwrap_or(s)
}

fn is_wildcard_pattern(alias: &str) -> bool {
    alias.contains('*') || alias.contains('?')
}

fn expand_tilde(path: &str, home: &Path) -> String {
    if path == "~" {
        return home.to_string_lossy().into_owned();
    }
    if let Some(rest) = path.strip_prefix("~/") {
        return home.join(rest).to_string_lossy().into_owned();
    }
    path.to_string()
}

fn resolve_include_paths(pattern: &str, base_dir: &Path, home: &Path) -> Vec<PathBuf> {
    let expanded = expand_tilde(pattern, home);
    let full = if Path::new(&expanded).is_absolute() {
        PathBuf::from(&expanded)
    } else {
        base_dir.join(&expanded)
    };
    // Simple single-level glob support (`conf.d/*` or `conf.d/*.conf`).
    if let Some(file_name) = full.file_name().and_then(|s| s.to_str())
        && (file_name.contains('*') || file_name.contains('?'))
    {
        let Some(parent) = full.parent() else {
            return Vec::new();
        };
        let Ok(read_dir) = std::fs::read_dir(parent) else {
            return Vec::new();
        };
        let mut matched: Vec<PathBuf> = read_dir
            .filter_map(|entry| entry.ok())
            .map(|entry| entry.path())
            .filter(|p| p.is_file())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|name| simple_glob_match(file_name, name))
            })
            .collect();
        matched.sort();
        return matched;
    }
    if full.is_file() {
        vec![full]
    } else {
        Vec::new()
    }
}

fn simple_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0usize, 0usize);
    let (mut star_p, mut star_t) = (None, 0usize);
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star_p = Some(pi);
            pi += 1;
            star_t = ti;
        } else if let Some(sp) = star_p {
            pi = sp + 1;
            star_t += 1;
            ti = star_t;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hosts_skips_wildcards_and_expands_tilde() {
        let home = Path::new("/Users/tester");
        let cfg = r#"
# Global defaults (should be skipped as wildcard)
Host *
    ServerAliveInterval 60

Host prod-api prod-worker
    HostName 10.0.1.20
    User deploy
    Port 2222
    IdentityFile ~/.ssh/id_prod
    ProxyJump bastion

Host bastion
    HostName=bastion.example.com
    User=ops
"#;
        let (hosts, includes) = parse_ssh_config_str(cfg, home);
        assert!(includes.is_empty());
        assert_eq!(hosts.len(), 3);
        assert_eq!(hosts[0].alias, "prod-api");
        assert_eq!(hosts[0].hostname, "10.0.1.20");
        assert_eq!(hosts[0].user.as_deref(), Some("deploy"));
        assert_eq!(hosts[0].port, Some(2222));
        assert_eq!(
            hosts[0].identity_file.as_deref(),
            Some("/Users/tester/.ssh/id_prod")
        );
        assert_eq!(hosts[0].proxy_jump.as_deref(), Some("bastion"));
        assert_eq!(hosts[1].alias, "prod-worker");
        assert_eq!(hosts[2].alias, "bastion");
        assert_eq!(hosts[2].hostname, "bastion.example.com");
    }

    #[test]
    fn follows_include_globs_and_guards_cycles() {
        let dir = tempfile::tempdir().unwrap();
        let conf_d = dir.path().join("conf.d");
        std::fs::create_dir_all(&conf_d).unwrap();
        let main_cfg = dir.path().join("config");
        let sub_cfg = conf_d.join("work.conf");

        std::fs::write(
            &main_cfg,
            "Include conf.d/*.conf\nHost alpha\n  HostName 1.2.3.4\n",
        )
        .unwrap();
        std::fs::write(
            &sub_cfg,
            format!(
                "Include {}\nHost beta\n  HostName 5.6.7.8\n  User root\n",
                main_cfg.display()
            ),
        )
        .unwrap();

        let hosts = parse_ssh_config_file(&main_cfg, dir.path());
        let aliases: Vec<&str> = hosts.iter().map(|h| h.alias.as_str()).collect();
        assert_eq!(aliases, ["alpha", "beta"]);
    }
}
