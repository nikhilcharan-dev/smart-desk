use super::traits::{PackageManager, PackageInfo};

pub struct ZypperManager;

impl PackageManager for ZypperManager {
    fn name(&self) -> &str {
        "Zypper (openSUSE/SLES)"
    }

    fn check_exists_cmd(&self) -> &str {
        "command -v zypper"
    }

    fn update_cmd(&self) -> &str {
        "zypper --non-interactive refresh"
    }

    fn list_upgradable_cmd(&self) -> &str {
        "zypper --non-interactive --quiet list-updates"
    }

    fn upgrade_cmd(&self) -> &str {
        "zypper --non-interactive update"
    }

    fn install_cmd(&self, pkg: &str) -> String {
        format!("zypper --non-interactive install {pkg}")
    }

    fn parse_upgradable(&self, output: &str) -> Vec<PackageInfo> {
        // Output format (pipe table):
        // S | Repository          | Name   | Current Version | Available Version | Arch
        // --+---------------------+--------+-----------------+-------------------+-------
        // v | Update repository   | curl   | 8.0.1-1.1       | 8.0.1-2.1         | x86_64
        output
            .lines()
            .filter_map(|line| {
                let cols: Vec<&str> = line.split('|').map(|c| c.trim()).collect();
                if cols.len() < 6 {
                    return None;
                }
                // Header row and the "--+--" separator carry no package.
                if cols[0] == "S" || cols[2] == "Name" || line.trim_start().starts_with('-') {
                    return None;
                }
                Some(PackageInfo {
                    name: cols[2].to_string(),
                    old_version: cols[3].to_string(),
                    new_version: cols[4].to_string(),
                    source: cols[1].to_string(),
                    arch: cols[5].to_string(),
                })
            })
            .collect()
    }
}
