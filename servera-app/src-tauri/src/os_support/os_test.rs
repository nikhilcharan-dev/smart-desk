use super::*;
use super::traits::{PackageManager, SystemMonitor};

#[test]
fn test_detect_apt() {
    let mock_cmd = |cmd: &str| {
        if cmd == "command -v apt-get" {
            Ok("/usr/bin/apt-get".to_string())
        } else {
            Err("not found".to_string())
        }
    };
    let mgr = detect_package_manager(mock_cmd).unwrap();
    assert!(mgr.name().contains("APT"));
}

#[test]
fn test_detect_yum() {
    let mock_cmd = |cmd: &str| {
        if cmd == "command -v dnf || command -v yum" {
            Ok("/usr/bin/dnf".to_string())
        } else {
            Err("not found".to_string())
        }
    };
    let mgr = detect_package_manager(mock_cmd).unwrap();
    assert!(mgr.name().contains("YUM"));
}

#[test]
fn test_detect_pacman() {
    let mock_cmd = |cmd: &str| {
        if cmd == "command -v pacman" {
            Ok("/usr/bin/pacman".to_string())
        } else {
            Err("not found".to_string())
        }
    };
    let mgr = detect_package_manager(mock_cmd).unwrap();
    assert!(mgr.name().contains("Pacman"));
}

#[test]
fn test_detect_none() {
    let mock_cmd = |_: &str| Err("not found".to_string());
    let mgr = detect_package_manager(mock_cmd);
    assert!(mgr.is_none());
}

#[test]
fn test_linux_monitor_parsing() {
    let monitor = linux_monitor::LinuxMonitor;
    let mock_output = r#"
up 2 hours, 30 minutes
---
              total        used        free      shared  buff/cache   available
Mem:           8192        4096        2048         100        2048        3072
---
Filesystem      Size  Used Avail Use% Mounted on
/dev/sda1        50G        10G        40G    20% /
---
PRETTY_NAME="Ubuntu 22.04 LTS"
---
cpu  12345 678 9012 345678 90 12 34 0 0 0
---
 eth0: 1000 2000    0    0    0     0          0          0     3000 4000    0    0    0     0          0          0
---
  PID  %CPU  %MEM COMMAND
 1234  12.5   2.0  rust_process
---
45000"#.trim();
    
    let metrics = monitor.parse_stats(mock_output).unwrap();
    assert_eq!(metrics.os_name, "Ubuntu 22.04 LTS");
    assert_eq!(metrics.mem_total_mb, 8192);
    assert_eq!(metrics.mem_used_mb, 4096);
    assert_eq!(metrics.mem_pct, 50.0);
    assert!(metrics.uptime.contains("2 hours"));
    assert_eq!(metrics.disk_usage[0].pct, 20.0);
}

#[test]
fn test_apt_update_parsing() {
    let mgr = apt::AptManager;
    let mock_output = "curl/jammy-updates 7.81.0-1ubuntu1.20 amd64 [upgradable from: 7.81.0-1ubuntu1.19]";
    let updates = mgr.parse_upgradable(mock_output);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].name, "curl");
    assert_eq!(updates[0].old_version, "7.81.0-1ubuntu1.19");
}

#[test]
fn test_detect_zypper() {
    let mock_cmd = |cmd: &str| {
        if cmd == "command -v zypper" {
            Ok("/usr/bin/zypper".to_string())
        } else {
            Err("not found".to_string())
        }
    };
    let mgr = detect_package_manager(mock_cmd).unwrap();
    assert!(mgr.name().contains("Zypper"));
}

#[test]
fn test_detect_apk() {
    let mock_cmd = |cmd: &str| {
        if cmd == "command -v apk" {
            Ok("/sbin/apk".to_string())
        } else {
            Err("not found".to_string())
        }
    };
    let mgr = detect_package_manager(mock_cmd).unwrap();
    assert!(mgr.name().contains("APK"));
}

#[test]
fn test_zypper_update_parsing() {
    let mgr = zypper::ZypperManager;
    let out = "S | Repository        | Name | Current Version | Available Version | Arch\n\
--+-------------------+------+-----------------+-------------------+-------\n\
v | Update repository | curl | 8.0.1-1.1       | 8.0.1-2.1         | x86_64\n\
v | Main Repository   | bash | 5.2-1.1         | 5.2-2.1           | x86_64\n";
    let updates = mgr.parse_upgradable(out);
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0].name, "curl");
    assert_eq!(updates[0].old_version, "8.0.1-1.1");
    assert_eq!(updates[0].new_version, "8.0.1-2.1");
    assert_eq!(updates[0].source, "Update repository");
    assert_eq!(updates[0].arch, "x86_64");
}

#[test]
fn test_apk_update_parsing() {
    let mgr = apk::ApkManager;
    let out = "curl-8.5.0-r1 x86_64 {curl} (MIT) [upgradable from: curl-8.5.0-r0]\n\
libc-utils-0.7.2-r5 x86_64 {libc-dev} (BSD) [upgradable from: libc-utils-0.7.2-r4]\n\
fetch: noise line\n";
    let updates = mgr.parse_upgradable(out);
    assert_eq!(updates.len(), 2);
    assert_eq!(updates[0].name, "curl");
    assert_eq!(updates[0].new_version, "8.5.0-r1");
    assert_eq!(updates[0].old_version, "8.5.0-r0");
    assert_eq!(updates[1].name, "libc-utils");
    assert_eq!(updates[1].source, "libc-dev");
}

use crate::ssh_client::RemoteOs;

#[test]
fn test_ps_linux_parsing() {
    let out = "USER         PID %CPU %MEM COMMAND\n\
root           1  0.0  0.1 /sbin/init splash\n\
www-data     812 12.5  3.2 nginx: worker process\n";
    let p = processes::parse(RemoteOs::Linux, out);
    assert_eq!(p.len(), 2);
    assert_eq!(p[1].user, "www-data");
    assert_eq!(p[1].pid, 812);
    assert_eq!(p[1].cpu, 12.5);
    assert_eq!(p[1].command, "nginx: worker process");
}

#[test]
fn test_ps_macos_bsd_parsing() {
    let out = "USER               PID  %CPU %MEM COMMAND\n\
me                 501   3.1  0.4 /Applications/Foo Bar.app/Contents/MacOS/Foo Bar\n";
    let p = processes::parse(RemoteOs::Darwin, out);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].command, "/Applications/Foo Bar.app/Contents/MacOS/Foo Bar");
    assert_eq!(p[0].mem, 0.4);
}

#[test]
fn test_ps_busybox_has_no_cpu_columns() {
    let out = "USER     PID   VSZ  COMMAND\n\
root       1  1624  /sbin/init\n";
    let p = processes::parse(RemoteOs::Linux, out);
    assert_eq!(p.len(), 1);
    assert_eq!(p[0].cpu, 0.0);
    assert_eq!(p[0].command, "/sbin/init");
}

#[test]
fn test_windows_process_parsing() {
    let p = processes::parse(RemoteOs::Windows, "4120|7.5|1.2|chrome\r\n88|0|0.1|svchost\r\n");
    assert_eq!(p.len(), 2);
    assert_eq!(p[0].pid, 4120);
    assert_eq!(p[0].cpu, 7.5);
    assert_eq!(p[1].command, "svchost");
}

#[test]
fn test_kill_cmd_per_os() {
    assert_eq!(processes::kill_cmd(RemoteOs::Linux, 42), "kill -9 42");
    assert_eq!(processes::kill_cmd(RemoteOs::Windows, 42), "taskkill /F /PID 42");
}

#[test]
fn test_ports_ss_parsing() {
    let out = "#fmt:ss\nState Recv-Q Send-Q Local Address:Port Peer Address:Port Process\n\
LISTEN 0 4096 0.0.0.0:22 0.0.0.0:* users:((\"sshd\",pid=801,fd=3))\n\
LISTEN 0 511 [::]:80 [::]:* users:((\"nginx\",pid=900,fd=6),(\"nginx\",pid=901,fd=6))\n\
LISTEN 0 128 127.0.0.1:631 0.0.0.0:*\n";
    let p = ports::parse(RemoteOs::Linux, out);
    assert_eq!(p.len(), 3);
    assert_eq!((p[0].port, p[0].pid, p[0].process.as_str()), (22, Some(801), "sshd"));
    assert_eq!(p[1].port, 80);
    assert_eq!(p[1].address, "::");
    assert_eq!(p[1].pid, Some(900));
    assert_eq!(p[2].pid, None);
}

#[test]
fn test_ports_netstat_parsing() {
    let out = "#fmt:netstat\nActive Internet connections (only servers)\n\
Proto Recv-Q Send-Q Local Address           Foreign Address         State       PID/Program name\n\
tcp        0      0 0.0.0.0:22              0.0.0.0:*               LISTEN      801/sshd\n\
tcp6       0      0 :::8080                 :::*                    LISTEN      -\n";
    let p = ports::parse(RemoteOs::Linux, out);
    assert_eq!(p.len(), 2);
    assert_eq!((p[0].port, p[0].pid, p[0].process.as_str()), (22, Some(801), "sshd"));
    assert_eq!((p[1].port, p[1].pid), (8080, None));
}

#[test]
fn test_ports_lsof_parsing() {
    let out = "#fmt:lsof\nCOMMAND   PID USER   FD   TYPE DEVICE SIZE/OFF NODE NAME\n\
node     1234   me   20u  IPv4 0xabc      0t0  TCP *:3000 (LISTEN)\n\
node     1234   me   21u  IPv6 0xdef      0t0  TCP [::1]:3000 (LISTEN)\n";
    let p = ports::parse(RemoteOs::Darwin, out);
    assert_eq!(p.len(), 2);
    assert_eq!((p[0].port, p[0].pid, p[0].process.as_str()), (3000, Some(1234), "node"));
}

#[test]
fn test_ports_sockstat_parsing() {
    let out = "#fmt:sockstat\nUSER COMMAND PID FD PROTO LOCAL ADDRESS FOREIGN ADDRESS\n\
root sshd 801 4 tcp6 *:22 *:*\n\
root sshd 801 5 tcp4 *:22 *:*\n\
root ntpd 77 20 udp4 *:123 *:*\n";
    let p = ports::parse(RemoteOs::Linux, out);
    assert_eq!(p.len(), 1);
    assert_eq!((p[0].port, p[0].pid), (22, Some(801)));
}

#[test]
fn test_ports_windows_parsing() {
    let p = ports::parse(RemoteOs::Windows, "0.0.0.0|135|1020|svchost\r\n::|445|4|\r\n");
    assert_eq!(p.len(), 2);
    assert_eq!((p[0].port, p[0].pid, p[0].process.as_str()), (135, Some(1020), "svchost"));
    assert_eq!(p[1].pid, Some(4));
}

#[test]
fn test_firewall_backend_choice() {
    use firewall::{choose_backend, Backend};
    assert_eq!(choose_backend("ufw:yes\nfirewalld:\nfirewalld_active:"), Some(Backend::Ufw));
    assert_eq!(choose_backend("ufw:\nfirewalld:yes\nfirewalld_active:inactive"), Some(Backend::Firewalld));
    // Both installed: the running one wins.
    assert_eq!(choose_backend("ufw:yes\nfirewalld:yes\nfirewalld_active:active"), Some(Backend::Firewalld));
    assert_eq!(choose_backend("ufw:yes\nfirewalld:yes\nfirewalld_active:inactive"), Some(Backend::Ufw));
    assert_eq!(choose_backend("ufw:\nfirewalld:\nfirewalld_active:"), None);
}

#[test]
fn test_firewall_install_package() {
    assert_eq!(firewall::install_package("Zypper (openSUSE/SLES)"), Some("firewalld"));
    assert_eq!(firewall::install_package("YUM/DNF (RHEL/CentOS)"), Some("firewalld"));
    assert_eq!(firewall::install_package("APT (Debian/Ubuntu)"), Some("ufw"));
    assert_eq!(firewall::install_package("APK (Alpine Linux)"), Some("ufw"));
    assert_eq!(firewall::install_package("Homebrew (macOS)"), None);
}

#[test]
fn test_ufw_status_parsing() {
    let out = "Status: active\n\n     To                         Action      From\n     --                         ------      ----\n\
[ 1] 22/tcp                     ALLOW IN    Anywhere\n\
[ 2] 8000:8100/tcp              DENY IN     10.0.0.0/8\n\
[ 3] Nginx Full                 ALLOW IN    Anywhere (v6)\n";
    let s = firewall::Backend::Ufw.parse_status(out).unwrap();
    assert!(s.active);
    assert_eq!(s.rules.len(), 3);
    assert_eq!((s.rules[0].id.as_str(), s.rules[0].target.as_str(), s.rules[0].action.as_str()), ("1", "22/tcp", "ALLOW IN"));
    assert_eq!(s.rules[1].from, "10.0.0.0/8");
    assert_eq!(s.rules[2].target, "Nginx Full");
    assert!(!firewall::Backend::Ufw.parse_status("Status: inactive\n").unwrap().active);
    assert!(firewall::Backend::Ufw.parse_status("garbage").is_err());
}

#[test]
fn test_firewalld_status_parsing() {
    let out = "#state:running\npublic\n  target: default\n  interfaces: eth0\n  sources: \n  services: dhcpv6-client ssh\n  ports: 8080/tcp 9000-9100/udp\n  protocols: \n  forward: yes\n  rich rules: \n\trule port port=\"22\" protocol=\"tcp\" reject\n\trule family=\"ipv4\" source address=\"10.1.1.1\" service name=\"http\" accept\n";
    let s = firewall::Backend::Firewalld.parse_status(out).unwrap();
    assert!(s.active);
    assert_eq!(s.zone.as_deref(), Some("public"));
    let ids: Vec<&str> = s.rules.iter().map(|r| r.id.as_str()).collect();
    assert_eq!(&ids[..4], ["service:dhcpv6-client", "service:ssh", "port:8080/tcp", "port:9000-9100/udp"]);
    assert_eq!(s.rules.len(), 6);
    assert_eq!((s.rules[4].target.as_str(), s.rules[4].action.as_str()), ("22/tcp", "REJECT"));
    assert_eq!((s.rules[5].target.as_str(), s.rules[5].action.as_str(), s.rules[5].from.as_str()), ("http", "ALLOW", "10.1.1.1"));
    assert!(!firewall::Backend::Firewalld.parse_status("#state:not running\n").unwrap().active);
}

#[test]
fn test_firewall_commands_are_built_safely() {
    use firewall::Backend::{Firewalld, Ufw};
    assert_eq!(Ufw.add_rule_cmd("allow", "8080", "tcp").unwrap(), "ufw allow 8080/tcp");
    assert_eq!(Ufw.add_rule_cmd("deny", "8000-8100", "udp").unwrap(), "ufw deny 8000:8100/udp");
    assert_eq!(Ufw.add_rule_cmd("allow", "OpenSSH", "tcp").unwrap(), "ufw allow 'OpenSSH'");
    assert!(Ufw.add_rule_cmd("allow", "8000:8100", "any").is_err());
    assert_eq!(Ufw.delete_rule_cmd("3").unwrap(), "ufw --force delete 3");
    // Injection attempts are rejected, not escaped into a command.
    assert!(Ufw.add_rule_cmd("allow", "80; rm -rf /", "tcp").is_err());
    assert!(Ufw.add_rule_cmd("allow", "$(reboot)", "tcp").is_err());
    assert!(Ufw.add_rule_cmd("allow;id", "80", "tcp").is_err());
    assert!(Ufw.add_rule_cmd("allow", "80", "tcp;id").is_err());
    assert!(Ufw.add_rule_cmd("allow", "70000", "tcp").is_err());
    assert!(Ufw.delete_rule_cmd("1; reboot").is_err());
    assert!(Firewalld.delete_rule_cmd("port:80/tcp;id").is_err());
    assert!(Firewalld.delete_rule_cmd("nope:1").is_err());

    let c = Firewalld.add_rule_cmd("allow", "8080", "any").unwrap();
    assert!(c.contains("--add-port=8080/tcp") && c.contains("--add-port=8080/udp") && c.contains("--reload"));
    let c = Firewalld.add_rule_cmd("deny", "22", "tcp").unwrap();
    assert!(c.contains("add-rich-rule") && c.contains("reject"));
    let c = Firewalld.delete_rule_cmd("service:ssh").unwrap();
    assert!(c.contains("--remove-service=") && c.contains("ssh"));
    let c = Firewalld.delete_rule_cmd("rich:rule port port=\"22\" protocol=\"tcp\" reject").unwrap();
    assert!(c.contains("--remove-rich-rule="));
}

// ── services ────────────────────────────────────────────────────────────────

#[test]
fn test_services_detect() {
    use services::{detect, InitSystem};
    assert_eq!(detect(RemoteOs::Linux, "systemd\n").init, Some(InitSystem::Systemd));
    assert_eq!(detect(RemoteOs::Darwin, "").init, Some(InitSystem::Launchd));
    assert_eq!(detect(RemoteOs::Windows, "").init, Some(InitSystem::Windows));
    let openrc = detect(RemoteOs::Linux, "openrc\n");
    assert!(openrc.init.is_none() && openrc.reason.unwrap().contains("OpenRC"));
    let offline = detect(RemoteOs::Linux, "systemd-offline\n");
    assert!(offline.init.is_none() && offline.reason.unwrap().contains("PID 1"));
    assert!(detect(RemoteOs::Linux, "").init.is_none());
}

#[test]
fn test_systemd_service_listing() {
    let out = "#units
cron.service                       loaded    active   running Regular background program processing daemon
nginx.service                      loaded    failed   failed  A high performance web server and a reverse proxy server
getty@tty1.service                 loaded    active   running Getty on tty1
ssh.service                        loaded    active   running OpenBSD Secure Shell server
plymouth-quit.service              not-found inactive dead    plymouth-quit.service
systemd-journald.service           loaded    active   running Journal Service
dev-sda1.swap                      loaded    active   active  /dev/sda1
#files
cron.service                           enabled         enabled
getty@.service                         enabled         enabled
nginx.service                          disabled        enabled
postgresql.service                     disabled        enabled
systemd-journald.service               static          -
foo@.service                           disabled        enabled
ssh.service                            enabled         enabled
sshd.service                           alias           -
";
    let s = services::parse_list(services::InitSystem::Systemd, out);
    let names: Vec<&str> = s.iter().map(|e| e.name.as_str()).collect();
    // Not-found references, templates, aliases and non-service units are left
    // out; an installed-but-unloaded unit is added.
    assert_eq!(names, ["cron.service", "getty@tty1.service", "nginx.service", "postgresql.service", "ssh.service", "systemd-journald.service"]);

    let nginx = &s[2];
    assert_eq!((nginx.state.as_str(), nginx.sub.as_str()), ("failed", "failed"));
    assert_eq!(nginx.description, "A high performance web server and a reverse proxy server");
    assert_eq!((nginx.boot.as_deref(), nginx.on_boot, nginx.boot_toggle), (Some("disabled"), Some(false), true));
    // An instance takes its template's state.
    assert_eq!((s[1].on_boot, s[1].boot_toggle), (Some(true), true));
    let pg = &s[3];
    assert_eq!((pg.state.as_str(), pg.sub.as_str(), pg.description.as_str()), ("inactive", "dead", ""));
    let journald = &s[5];
    assert_eq!((journald.boot.as_deref(), journald.on_boot, journald.boot_toggle), (Some("static"), None, false));

    // Older systemd without --plain flags a failed unit with a bullet.
    let old = "#units\n● nginx.service loaded failed failed nginx\n#files\n";
    let s = services::parse_list(services::InitSystem::Systemd, old);
    assert_eq!((s[0].name.as_str(), s[0].state.as_str()), ("nginx.service", "failed"));
}

#[test]
fn test_launchd_service_listing() {
    let out = "PID\tStatus\tLabel
-\t0\tcom.apple.ftpd
512\t0\tcom.openssh.sshd
-\t78\tcom.example.broken
#disabled
disabled services = {
\t\"com.apple.ftpd\" => disabled
\t\"com.example.broken\" => enabled
}
login item associations = {
\t\"com.openssh.sshd\" => disabled
}
";
    let s = services::parse_list(services::InitSystem::Launchd, out);
    assert_eq!(s.len(), 3);
    let ftpd = s.iter().find(|e| e.name == "com.apple.ftpd").unwrap();
    assert_eq!((ftpd.state.as_str(), ftpd.on_boot), ("inactive", Some(false)));
    let sshd = s.iter().find(|e| e.name == "com.openssh.sshd").unwrap();
    // Only the `disabled services` block counts.
    assert_eq!((sshd.state.as_str(), sshd.pid, sshd.on_boot), ("active", Some(512), Some(true)));
    let broken = s.iter().find(|e| e.name == "com.example.broken").unwrap();
    assert_eq!((broken.state.as_str(), broken.sub.as_str()), ("failed", "exited 78"));
}

#[test]
fn test_windows_service_listing() {
    let out = "sshd|Running|Auto|1234|OpenSSH SSH Server\r\nwuauserv|Stopped|Manual|0|Windows Update\r\nBeep|Running|System|0|Beep\r\nMSSQL$SQLEXPRESS|Start Pending|Auto|0|SQL Server (SQLEXPRESS) | named\r\n";
    let s = services::parse_list(services::InitSystem::Windows, out);
    assert_eq!(s.len(), 4);
    let sshd = s.iter().find(|e| e.name == "sshd").unwrap();
    assert_eq!((sshd.state.as_str(), sshd.pid, sshd.on_boot, sshd.boot_toggle), ("active", Some(1234), Some(true), true));
    let wu = s.iter().find(|e| e.name == "wuauserv").unwrap();
    assert_eq!((wu.state.as_str(), wu.pid, wu.on_boot), ("inactive", None, Some(false)));
    let beep = s.iter().find(|e| e.name == "Beep").unwrap();
    assert!(!beep.boot_toggle);
    let sql = s.iter().find(|e| e.name == "MSSQL$SQLEXPRESS").unwrap();
    assert_eq!((sql.state.as_str(), sql.description.as_str()), ("activating", "SQL Server (SQLEXPRESS) | named"));
}

#[test]
fn test_service_commands_are_built_safely() {
    use services::{action_cmd, logs_cmd, follow_cmd, detail_cmd, InitSystem::*, ServiceAction::*};
    assert_eq!(action_cmd(Systemd, "nginx.service", Restart).unwrap(), "systemctl restart 'nginx.service'");
    assert_eq!(action_cmd(Systemd, "getty@tty1.service", Enable).unwrap(), "systemctl enable 'getty@tty1.service'");
    assert_eq!(action_cmd(Launchd, "com.openssh.sshd", Stop).unwrap(), "launchctl kill SIGTERM 'system/com.openssh.sshd'");
    assert_eq!(action_cmd(Launchd, "com.openssh.sshd", Restart).unwrap(), "launchctl kickstart -k 'system/com.openssh.sshd'");
    let win = action_cmd(Windows, "MSSQL$SQLEXPRESS", Disable).unwrap();
    assert!(win.contains("Set-Service -Name 'MSSQL$SQLEXPRESS' -StartupType Manual -ErrorAction Stop"));
    // cmd.exe receives the script as one quoted argument.
    assert_eq!(win.matches('"').count(), 2);
    assert_eq!(logs_cmd(Windows, "sshd", 200).unwrap().matches('"').count(), 2);
    assert_eq!(detail_cmd(Windows, "sshd").unwrap().matches('"').count(), 2);

    for bad in ["", "-x", "nginx; reboot", "$(reboot)", "a`id`", "a\nb", " nginx", "a'b", "a\"b", "a|b"] {
        assert!(action_cmd(Systemd, bad, Start).is_err(), "accepted {bad:?}");
        assert!(logs_cmd(Systemd, bad, 100).is_err(), "accepted {bad:?}");
    }

    assert_eq!(logs_cmd(Systemd, "ssh.service", 200).unwrap(), "journalctl -u 'ssh.service' -n 200 --no-pager -o short-iso 2>&1");
    assert!(logs_cmd(Systemd, "ssh.service", 999_999).unwrap().contains("-n 5000"));
    assert_eq!(follow_cmd(Systemd, "ssh.service").unwrap(), "journalctl -u 'ssh.service' -f -n 0 --no-pager -o short-iso");
    assert!(follow_cmd(Launchd, "com.openssh.sshd").unwrap().contains("process == \"sshd\""));
    assert!(follow_cmd(Windows, "sshd").is_err());
}

#[test]
fn test_service_action_labels() {
    use services::{action_label, ServiceAction::*};
    assert_eq!(action_label("nginx.service", Restart), "Restart service nginx.service");
    assert!(action_label("ssh.service", Stop).contains("SSH server"));
    assert!(action_label("com.openssh.sshd", Disable).contains("SSH server"));
    assert!(!action_label("ssh.service", Start).contains("SSH server"));
}

#[test]
fn test_service_detail_parsing() {
    use services::{parse_detail, InitSystem};
    let out = "Description=A high performance web server
ActiveState=active
SubState=running
UnitFileState=enabled
MainPID=812
ActiveEnterTimestamp=Wed 2026-12-16 10:00:00 UTC
ExecMainStatus=0
MemoryCurrent=10485760
TasksCurrent=18446744073709551615
Restart=on-failure
User=
FragmentPath=/lib/systemd/system/nginx.service
";
    let d = parse_detail(InitSystem::Systemd, out);
    let get = |l: &str| d.iter().find(|f| f.label == l).map(|f| f.value.as_str());
    assert_eq!(get("State"), Some("active (running)"));
    assert_eq!(get("Main PID"), Some("812"));
    assert_eq!(get("Memory"), Some("10.0 MiB"));
    assert_eq!(get("Unit file"), Some("/lib/systemd/system/nginx.service"));
    // Untracked counters, a zero exit status and empty values are dropped.
    assert_eq!((get("Tasks"), get("Last exit status"), get("Runs as")), (None, None, None));

    let out = "system/com.openssh.sshd = {
\tactive count = 1
\tpath = /System/Library/LaunchDaemons/ssh.plist
\tstate = running

\tprogram = /usr/libexec/sshd-keygen-wrapper
\targuments = {
\t\t/usr/libexec/sshd-keygen-wrapper
\t}
\tpid = 512
\truns = 3
\tlast exit code = 0
}
";
    let d = parse_detail(InitSystem::Launchd, out);
    let labels: Vec<&str> = d.iter().map(|f| f.label.as_str()).collect();
    assert_eq!(labels, ["State", "PID", "Last exit", "Runs", "Program", "Plist"]);
    assert_eq!(d[1].value, "512");

    let d = parse_detail(InitSystem::Windows, "Display name|OpenSSH SSH Server\r\nMain PID|0\r\nRun as|LocalSystem\r\nDescription|\r\n");
    assert_eq!(d.len(), 2);
}

// ── docker ──────────────────────────────────────────────────────────────────

#[test]
fn test_docker_references_are_validated() {
    use docker::{check_container, check_project, inspect_cmd, container_follow_cmd};
    for ok in ["a1b2c3d4e5f6", "web-1", "my_app.db"] {
        assert!(check_container(ok).is_ok(), "{ok}");
    }
    for bad in ["", "-rm", "x;id", "$(id)", "a b", "_x", "a'b"] {
        assert!(check_container(bad).is_err(), "accepted {bad:?}");
    }
    assert!(check_project("web_stack-2").is_ok());
    for bad in ["Web", "-web", "a;b", "", "a b"] {
        assert!(check_project(bad).is_err(), "accepted {bad:?}");
    }
    assert_eq!(inspect_cmd("web-1").unwrap(), "docker inspect --type container 'web-1'");
    assert_eq!(container_follow_cmd("web-1").unwrap(), "docker logs -f --tail 0 'web-1'");
}

#[test]
fn test_docker_stats_parsing() {
    let out = "a1b2c3d4e5f6|web|0.15%|12.5MiB / 1.944GiB|0.63%|1.2kB / 0B|0B / 4.1kB|3\n0f0f0f0f0f0f|db|105.20%|1.1GiB / 2GiB|55.00%|--|--|--\nbroken line\n";
    let s = docker::parse_stats(out);
    assert_eq!(s.len(), 2);
    assert_eq!((s[0].id.as_str(), s[0].name.as_str(), s[0].cpu, s[0].mem_pct), ("a1b2c3d4e5f6", "web", 0.15, 0.63));
    assert_eq!((s[0].mem_used.as_str(), s[0].mem_limit.as_str(), s[0].pids), ("12.5MiB", "1.944GiB", Some(3)));
    assert_eq!((s[1].cpu, s[1].pids), (105.2, None));
}

#[test]
fn test_docker_inspect_parsing() {
    let v = docker::parse_inspect("[{\"Id\":\"abc\",\"Name\":\"/web\"}]\n").unwrap();
    assert_eq!(v["Name"], "/web");
    assert!(docker::parse_inspect("[]").is_err());
    assert!(docker::parse_inspect("Error: No such container: x").is_err());
}

#[test]
fn test_compose_stack_merging() {
    let ls = r#"[{"Name":"web","Status":"running(2), exited(1)","ConfigFiles":"/srv/web/docker-compose.yml,/srv/web/docker-compose.override.yml"},{"Name":"old","Status":"exited(2)","ConfigFiles":"/opt/old/compose.yaml"}]"#;
    let found = "/srv/web/docker-compose.yml\n/home/u/My App/compose.yaml\n/srv/_Site.v2/docker-compose.yaml\n";
    let s = docker::merge_stacks(ls, found);
    assert_eq!(s.len(), 4);
    assert_eq!((s[0].name.as_str(), s[0].running, s[0].deployed, s[0].config_files.len()), ("web", 2, true, 2));
    assert_eq!((s[1].name.as_str(), s[1].running), ("old", 0));
    // Not deployed: named the way Compose names a directory.
    assert_eq!((s[2].name.as_str(), s[2].deployed, s[2].config_files[0].as_str()), ("myapp", false, "/home/u/My App/compose.yaml"));
    assert_eq!(s[3].name, "sitev2");
    // Compose v1 (no `ls`) or a failed ls: only what was found.
    assert_eq!(docker::merge_stacks("docker: 'compose' is not a docker command.", "/a/compose.yml\n").len(), 1);
}

#[test]
fn test_compose_commands_are_built_safely() {
    use docker::{compose_cmd, compose_follow_cmd, ComposeAction::*};
    let files = vec!["/srv/web/docker-compose.yml".to_string()];
    let c = compose_cmd(Some("web"), &files, Up).unwrap();
    assert!(c.starts_with("sh -c '"));
    assert!(c.contains("docker compose version"));
    assert!(c.contains(r#"cd '\''/srv/web'\'' && "$@" -p '\''web'\'' -f '\''/srv/web/docker-compose.yml'\'' up -d"#), "{c}");
    assert!(compose_cmd(None, &files, Down).unwrap().ends_with(" down'"));
    assert!(compose_cmd(Some("web"), &[], Logs).unwrap().contains("logs --no-color --tail 200"));
    assert!(compose_follow_cmd("web").unwrap().contains("logs -f --tail 0 --no-color"));

    assert!(compose_cmd(None, &[], Up).is_err());
    assert!(compose_cmd(Some("Web;id"), &files, Up).is_err());
    assert!(compose_cmd(None, &["relative/compose.yml".to_string()], Up).is_err());
    assert!(compose_cmd(None, &["/a/b\n/c.yml".to_string()], Up).is_err());
    assert!(compose_follow_cmd("x y").is_err());
}
