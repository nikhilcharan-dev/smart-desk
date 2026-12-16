use super::traits::{PackageManager, PackageInfo};

pub struct ApkManager;

/// Splits an apk "name-version-rN" token into (name, version). The version is
/// the last two hyphen-separated parts, since package names may contain hyphens.
fn split_name_version(token: &str) -> Option<(&str, &str)> {
    let last = token.rfind('-')?;
    let prev = token[..last].rfind('-')?;
    if prev == 0 {
        return None;
    }
    Some((&token[..prev], &token[prev + 1..]))
}

impl PackageManager for ApkManager {
    fn name(&self) -> &str {
        "APK (Alpine Linux)"
    }

    fn check_exists_cmd(&self) -> &str {
        "command -v apk"
    }

    fn update_cmd(&self) -> &str {
        "apk update"
    }

    fn list_upgradable_cmd(&self) -> &str {
        "apk list --upgradable 2>/dev/null"
    }

    fn upgrade_cmd(&self) -> &str {
        "apk upgrade"
    }

    fn install_cmd(&self, pkg: &str) -> String {
        format!("apk update && apk add {pkg}")
    }

    fn parse_upgradable(&self, output: &str) -> Vec<PackageInfo> {
        // Output format:
        // curl-8.5.0-r1 x86_64 {curl} (MIT) [upgradable from: curl-8.5.0-r0]
        output
            .lines()
            .filter(|l| l.contains("[upgradable from:"))
            .filter_map(|line| {
                let mut parts = line.split_whitespace();
                let new_token = parts.next()?;
                let arch = parts.next().unwrap_or("unknown");
                let (name, new_version) = split_name_version(new_token)?;

                let old_version = line
                    .find("upgradable from: ")
                    .and_then(|idx| {
                        let rest = &line[idx + "upgradable from: ".len()..];
                        let token = rest.split(']').next()?.trim();
                        split_name_version(token).map(|(_, v)| v.to_string())
                    })
                    .unwrap_or_else(|| "unknown".to_string());

                let source = line
                    .find('{')
                    .and_then(|s| line[s + 1..].find('}').map(|e| line[s + 1..s + 1 + e].to_string()))
                    .unwrap_or_else(|| "alpine".to_string());

                Some(PackageInfo {
                    name: name.to_string(),
                    old_version,
                    new_version: new_version.to_string(),
                    source,
                    arch: arch.to_string(),
                })
            })
            .collect()
    }
}
