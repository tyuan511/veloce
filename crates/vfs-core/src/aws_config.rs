//! Pure parser for AWS CLI profiles (`~/.aws/config` and `~/.aws/credentials`)
//! so S3-compatible accounts can be discovered and imported with one click.

use std::{collections::BTreeMap, path::Path};

/// One merged AWS profile ready to pre-fill an S3 connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AwsProfile {
    pub name: String,
    pub region: Option<String>,
    pub endpoint_url: Option<String>,
    pub access_key_id: Option<String>,
    pub secret_access_key: Option<String>,
}

/// Discover profiles from `~/.aws/config` and `~/.aws/credentials`.
pub fn discover_default_aws_profiles() -> Vec<AwsProfile> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let config_text = std::fs::read_to_string(home.join(".aws/config")).unwrap_or_default();
    let creds_text = std::fs::read_to_string(home.join(".aws/credentials")).unwrap_or_default();
    parse_aws_profiles(&config_text, &creds_text)
}

/// Parse profiles from explicit config and credentials paths (for tests).
pub fn parse_aws_files(config_path: &Path, creds_path: &Path) -> Vec<AwsProfile> {
    let config_text = std::fs::read_to_string(config_path).unwrap_or_default();
    let creds_text = std::fs::read_to_string(creds_path).unwrap_or_default();
    parse_aws_profiles(&config_text, &creds_text)
}

/// Merge INI sections from `~/.aws/config` (`[profile foo]` / `[default]`) and
/// `~/.aws/credentials` (`[foo]` / `[default]`).
pub fn parse_aws_profiles(config_text: &str, creds_text: &str) -> Vec<AwsProfile> {
    let mut profiles: BTreeMap<String, AwsProfile> = BTreeMap::new();

    for (section, pairs) in parse_ini(config_text) {
        let name = section
            .strip_prefix("profile ")
            .map(str::trim)
            .unwrap_or(section.as_str())
            .to_string();
        if name.is_empty() {
            continue;
        }
        let entry = profiles.entry(name.clone()).or_insert_with(|| AwsProfile {
            name,
            region: None,
            endpoint_url: None,
            access_key_id: None,
            secret_access_key: None,
        });
        for (k, v) in pairs {
            match k.as_str() {
                "region" => entry.region = Some(v),
                "endpoint_url" => entry.endpoint_url = Some(v),
                "aws_access_key_id" => entry.access_key_id = Some(v),
                "aws_secret_access_key" => entry.secret_access_key = Some(v),
                _ => {}
            }
        }
    }

    for (section, pairs) in parse_ini(creds_text) {
        let name = section.trim().to_string();
        if name.is_empty() {
            continue;
        }
        let entry = profiles.entry(name.clone()).or_insert_with(|| AwsProfile {
            name,
            region: None,
            endpoint_url: None,
            access_key_id: None,
            secret_access_key: None,
        });
        for (k, v) in pairs {
            match k.as_str() {
                "region" if entry.region.is_none() => entry.region = Some(v),
                "endpoint_url" if entry.endpoint_url.is_none() => entry.endpoint_url = Some(v),
                "aws_access_key_id" => entry.access_key_id = Some(v),
                "aws_secret_access_key" => entry.secret_access_key = Some(v),
                _ => {}
            }
        }
    }

    profiles
        .into_values()
        .filter(|p| p.access_key_id.is_some() || p.endpoint_url.is_some() || p.region.is_some())
        .collect()
}

fn parse_ini(text: &str) -> Vec<(String, Vec<(String, String)>)> {
    let mut sections: Vec<(String, Vec<(String, String)>)> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[')
            && let Some(end) = rest.find(']')
        {
            let name = rest[..end].trim().to_string();
            sections.push((name, Vec::new()));
            continue;
        }
        if let Some((_, pairs)) = sections.last_mut()
            && let Some((k, v)) = line.split_once('=')
        {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim().to_string();
            if !key.is_empty() && !val.is_empty() {
                pairs.push((key, val));
            }
        }
    }
    sections
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_config_and_credentials_profiles() {
        let config = r#"
[default]
region = us-east-1

[profile r2]
region = auto
endpoint_url = https://acct.r2.cloudflarestorage.com
"#;
        let creds = r#"
[default]
aws_access_key_id = AKIA_DEFAULT
aws_secret_access_key = SECRET_DEFAULT

[r2]
aws_access_key_id = AKIA_R2
aws_secret_access_key = SECRET_R2
"#;
        let profiles = parse_aws_profiles(config, creds);
        assert_eq!(profiles.len(), 2);
        assert_eq!(profiles[0].name, "default");
        assert_eq!(profiles[0].region.as_deref(), Some("us-east-1"));
        assert_eq!(profiles[0].access_key_id.as_deref(), Some("AKIA_DEFAULT"));
        assert_eq!(profiles[1].name, "r2");
        assert_eq!(
            profiles[1].endpoint_url.as_deref(),
            Some("https://acct.r2.cloudflarestorage.com")
        );
        assert_eq!(profiles[1].secret_access_key.as_deref(), Some("SECRET_R2"));
    }

    #[test]
    fn handles_missing_or_empty_files() {
        let dir = tempfile::tempdir().unwrap();
        let profiles = parse_aws_files(&dir.path().join("missing"), &dir.path().join("nope"));
        assert!(profiles.is_empty());
    }
}
