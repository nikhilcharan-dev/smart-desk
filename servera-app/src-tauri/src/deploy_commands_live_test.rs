//! End-to-end run of the Deployments commands against the disposable container in
//! `../deploy-rig/Dockerfile` (its header has the `docker run` lines). It
//! installs npm packages inside the container. Never point it at a real host.
//!
//!   cargo test deploy_rig -- --ignored --nocapture

use std::process::Command;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Listener, Manager};

use super::*;

const IDENTIFIER: &str = "com.servera.smartdesk.deploy-livetest";
const CONTAINER: &str = "servera-deploy-test";
const APP: &str = "shop";
const SID: &str = "deploy-live";

fn sh(script: &str) -> String {
    let out = Command::new("docker").args(["exec", CONTAINER, "bash", "-c", script]).output().expect("run docker");
    format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr)).trim().to_string()
}

/// Commit `edit` to the sample repository and push it, as its owner.
fn push(edit: &str) {
    let script = format!(
        "set -e; export HOME=/home/deploy; rm -rf /tmp/push; git clone -q /srv/git/shop.git /tmp/push; cd /tmp/push; \
         git config user.name rig; git config user.email rig@localhost; {edit}; git commit -qam change; git push -q origin main"
    );
    let out = Command::new("docker").args(["exec", "-u", "deploy", CONTAINER, "bash", "-c", &script]).output().expect("run docker");
    assert!(out.status.success(), "push failed: {}", String::from_utf8_lossy(&out.stderr));
}

async fn finished(app: &AppHandle, what: &str) -> server::DeployStatus {
    let start = Instant::now();
    loop {
        let status = deploy_status(app.state(), SID.into(), APP.into()).await.expect("status");
        if !matches!(status.state.as_str(), "queued" | "running") {
            println!("[{what}] {} at step {:?} after {:?}", status.state, status.step, start.elapsed());
            return status;
        }
        assert!(start.elapsed() < Duration::from_secs(420), "{what}: still {} after 7 minutes", status.state);
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}

fn log_tail() -> String {
    sh(&format!("tail -n 40 {}/{APP}/logs/latest.log", deploy::APPS_DIR))
}

async fn find(app: &AppHandle, name: &str) -> detect::App {
    let scan = apps_scan(app.state(), SID.into(), false).await.expect("scan");
    scan.apps
        .iter()
        .find(|a| a.name == name)
        .cloned()
        .unwrap_or_else(|| panic!("no app {name} in {:#?}", scan.apps))
}

async fn control(app: &AppHandle, kind: &str, action: Action, names: &[&str]) {
    let request = ControlRequest {
        kind: kind.into(),
        action,
        names: names.iter().map(|s| s.to_string()).collect(),
        user: String::new(),
        app: if kind == "managed" { APP.into() } else { String::new() },
    };
    app_control(app.state(), SID.into(), request).await.expect("control");
}

/// Follow a log until `needle` shows up.
async fn follows(app: &AppHandle, path: &str, needle: &str) {
    let id = format!("log-{}", path.len());
    let seen = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let sink = seen.clone();
    let listener = app.listen(format!("log-stream:{id}"), move |e| {
        sink.lock().unwrap().push_str(e.payload());
    });
    crate::start_log_stream(
        app.clone(), app.state(), SID.into(), id.clone(), path.into(), String::new(), String::new(), 22, None, None, None, None,
    )
    .await
    .expect("start log stream");
    let start = Instant::now();
    while !seen.lock().unwrap().contains(needle) {
        assert!(start.elapsed() < Duration::from_secs(30), "{path}: no {needle:?} in {:?}", seen.lock().unwrap());
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    crate::stop_log_stream(app.state(), id);
    app.unlisten(listener);
    println!("[logs] {path} shows {needle:?}");
}

/// A stand-in program on the server's PATH, for what the rig cannot really do.
fn stub(name: &str, script: &str) {
    let path = format!("/usr/local/bin/{name}");
    sh(&format!("cat > {path} <<'STUB'\n#!/bin/sh\n{script}\nSTUB\nchmod 755 {path}"));
}

/// `deploy.sh --if-changed` the way cron runs it: hardly any environment.
fn cron_run() {
    sh(&format!("su deploy -s /bin/sh -c 'env -i HOME=/home/deploy /bin/bash {}/{APP}/deploy.sh --if-changed'", deploy::APPS_DIR));
}

fn deploy_logs() -> String {
    sh(&format!("ls {}/{APP}/logs | grep -c deploy-", deploy::APPS_DIR))
}

async fn scenarios(app: AppHandle) {
    crate::start_ssh_session(
        app.clone(), app.state(), SID.into(), "127.0.0.1".into(), "deploy".into(), 12231,
        Some("deploypass".into()), None, None, None,
    )
    .await
    .expect("log in to the rig");

    // ── 1. A fresh server: preflight, then the root setup script.
    let before = deploy_preflight(app.state(), SID.into()).await.expect("preflight");
    println!("[preflight] missing before setup: {:?}", before.missing);
    assert_eq!(before.missing, vec![format!("{} (writable)", deploy::APPS_DIR)]);
    deploy_setup_server(app.state(), SID.into()).await.expect("setup");
    let after = deploy_preflight(app.state(), SID.into()).await.expect("preflight");
    assert!(after.missing.is_empty(), "{:?}", after.missing);

    // ── 2. Read the repository.
    let analysis = deploy_analyze(app.state(), SID.into(), APP.into(), "/srv/git/shop.git".into(), "main".into())
        .await
        .expect("analyze");
    println!("[analyze] {:#?}", analysis.services);
    let mut services: Vec<pipeline::Service> = analysis.services.iter().map(|p| p.service.clone()).collect();
    assert_eq!(services.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), vec!["api", "web"]);
    // The sample has no lockfile, so the proposal is `npm install`.
    assert_eq!(services[0].install, "npm install");
    services[0].port = 5000;

    // ── 3. MongoDB is not available inside the rig; use the sibling container.
    let config = DeployConfig {
        name: APP.into(),
        repo: "/srv/git/shop.git".into(),
        branch: "main".into(),
        services,
        listen: 8080,
        health_path: "/api/hello".into(),
        ..DeployConfig::default()
    };
    let env = std::collections::BTreeMap::from([
        ("api".to_string(), "MONGO_URI=mongodb://servera-deploy-mongo:27017/shop\nGREETING=first\n".to_string()),
        ("web".to_string(), "VITE_TITLE=Rig shop\n".to_string()),
    ]);
    deploy_start(app.state(), SID.into(), config.clone(), Some(env)).await.expect("start");
    let first = finished(&app, "first deploy").await;
    assert_eq!(first.state, "succeeded", "{}", log_tail());
    let hello = sh("sleep 2; curl -s http://127.0.0.1:8080/api/hello");
    println!("[served] /api/hello through nginx -> {hello}");
    assert!(hello.contains("\"greeting\":\"first\"") && hello.contains("\"mongo\":true"), "{hello}");
    assert!(sh("curl -s http://127.0.0.1:8080/").contains("<div id=\"root\">"));
    assert!(sh(&format!("grep -l 'Rig shop' {}/{APP}/current/client/dist/assets/*.js", deploy::APPS_DIR)).ends_with(".js"));
    assert_eq!(sh(&format!("stat -c %a {}/{APP}/shared/api.env", deploy::APPS_DIR)), "600");

    // ── 4. Detection sees it as one managed MERN app.
    let shop = find(&app, APP).await;
    println!("[scan] {shop:#?}");
    assert!(shop.managed && shop.mongo && shop.express && shop.react);
    assert_eq!(shop.status, "running");
    assert_eq!(shop.procs.len(), 1);
    assert_eq!(shop.procs[0].name, "shop-api");
    assert_eq!(shop.procs[0].ports, vec![5000]);
    assert!(shop.procs[0].uptime_secs.is_some());
    assert!(!serde_json::to_string(&shop).unwrap().contains("servera-deploy-mongo:27017"), "env values leaked");

    // ── 5. Control, and an env change picked up by a restart.
    control(&app, "managed", Action::Stop, &["api"]).await;
    assert_eq!(find(&app, APP).await.status, "stopped");
    control(&app, "managed", Action::Start, &["api"]).await;
    assert_eq!(find(&app, APP).await.status, "running");
    let env_path = format!("{}/{APP}/shared/api.env", deploy::APPS_DIR);
    app_env_write(app.state(), SID.into(), env_path.clone(), "MONGO_URI=mongodb://servera-deploy-mongo:27017/shop\nGREETING=changed\n".into())
        .await
        .expect("write env");
    assert_eq!(sh(&format!("stat -c %a {env_path}")), "600");
    assert!(sh("ls /home/deploy/.servera/env-backups").contains("api.env."));
    control(&app, "managed", Action::Restart, &["api"]).await;
    let changed = sh("sleep 3; curl -s http://127.0.0.1:8080/api/hello");
    assert!(changed.contains("\"greeting\":\"changed\""), "{changed}");

    follows(&app, "__pm2__:|shop-api", "api listening").await;
    follows(&app, &format!("__deploy__:{APP}"), "Deployed").await;

    // ── 6. A release that crashes is rejected and the old one stays up.
    push("sed -i 's/if (process.env.CRASH_ON_START)/if (true)/' server/index.js");
    deploy_start(app.state(), SID.into(), config.clone(), None).await.expect("start broken");
    let broken = finished(&app, "broken deploy").await;
    assert_eq!(broken.state, "failed", "{}", log_tail());
    assert_eq!(broken.current, first.current, "the previous release must stay current");
    let still = sh("sleep 3; curl -s http://127.0.0.1:8080/api/hello");
    assert!(still.contains("\"greeting\":\"changed\""), "{still}\n{}", log_tail());

    // ── 7. A good release, then back again.
    push("git revert --no-commit HEAD; sed -i \"s/process.env.GREETING || 'hello'/'two-' + process.env.GREETING/\" server/index.js");
    deploy_start(app.state(), SID.into(), config.clone(), None).await.expect("start second");
    let second = finished(&app, "second deploy").await;
    assert_eq!(second.state, "succeeded", "{}", log_tail());
    assert_ne!(second.current, first.current);
    assert!(sh("sleep 2; curl -s http://127.0.0.1:8080/api/hello").contains("two-changed"), "{}", log_tail());
    deploy_rollback(app.state(), SID.into(), APP.into(), first.current.clone()).await.expect("rollback");
    let back = finished(&app, "rollback").await;
    assert_eq!((back.state.as_str(), &back.current), ("succeeded", &first.current), "{}", log_tail());
    let old = sh("sleep 2; curl -s http://127.0.0.1:8080/api/hello");
    assert!(old.contains("\"greeting\":\"changed\""), "{old}");

    // ── 8. Auto-deploy timer on and off.
    deploy_autodeploy(app.state(), SID.into(), APP.into(), 5).await.expect("timer on");
    assert!(sh("crontab -l -u deploy").contains("--if-changed >/dev/null 2>&1 # servera:shop"));
    deploy_autodeploy(app.state(), SID.into(), APP.into(), 0).await.expect("timer off");
    assert!(!sh("crontab -l -u deploy 2>/dev/null").contains("servera:shop"));

    // What cron runs: nothing for an unchanged branch, a deploy for a new commit.
    // (The newest commit is the second release, already tried, then rolled back.)
    let logs = deploy_logs();
    cron_run();
    assert_eq!(deploy_logs(), logs, "an unchanged branch must not deploy");
    tokio::time::sleep(Duration::from_secs(1)).await;
    push("sed -i 's/two-/three-/' server/index.js");
    cron_run();
    let auto = finished(&app, "auto deploy").await;
    assert_eq!(auto.state, "succeeded", "{}", log_tail());
    assert!(sh("sleep 2; curl -s http://127.0.0.1:8080/api/hello").contains("three-changed"), "{}", log_tail());

    // ── Private repository over SSH, with the app's own key.
    let key = deploy_key(app.state(), SID.into(), APP.into()).await.expect("deploy key");
    assert!(key.starts_with("ssh-ed25519 ") && key.ends_with("servera-shop"), "{key}");
    sh(&format!(
        "install -d -m 700 -o deploy -g deploy /home/deploy/.ssh && echo '{key}' >> /home/deploy/.ssh/authorized_keys \
         && chown deploy: /home/deploy/.ssh/authorized_keys && chmod 600 /home/deploy/.ssh/authorized_keys"
    ));
    let private = "ssh://deploy@127.0.0.1/srv/git/shop.git";
    let over_ssh = deploy_analyze(app.state(), SID.into(), APP.into(), private.into(), "main".into()).await.expect("analyze over ssh");
    assert_eq!(over_ssh.services.len(), 2);
    println!("[ssh] the deploy key reads the repository");

    // ── Domain and TLS. certbot is a stand-in that writes a self-signed certificate.
    stub(
        "certbot",
        r#"for a; do [ "$p" = -d ] && d=$a; p=$a; done
mkdir -p /etc/letsencrypt/live/$d && openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=$d \
  -keyout /etc/letsencrypt/live/$d/privkey.pem -out /etc/letsencrypt/live/$d/fullchain.pem 2>/dev/null"#,
    );
    let mut domain = config.clone();
    domain.domain = "shop.test".into();
    deploy_start(app.state(), SID.into(), domain, None).await.expect("start with a domain");
    assert_eq!(finished(&app, "domain deploy").await.state, "succeeded", "{}", log_tail());
    deploy_ssl(app.state(), SID.into(), APP.into(), String::new()).await.expect("certificate");
    let tls = sh("curl -sk --resolve shop.test:443:127.0.0.1 https://shop.test/api/hello");
    assert!(tls.contains("three-changed"), "{tls}");
    assert!(sh("curl -s -o /dev/null -w '%{redirect_url}' -H 'Host: shop.test' http://127.0.0.1/x").starts_with("https://shop.test"));
    let shop = find(&app, APP).await;
    assert_eq!(shop.domains, vec![detect::Domain { name: "shop.test".into(), listen: 443 }]);
    assert!(!deploy_publish(app.state(), SID.into(), APP.into()).await.expect("publish"), "nothing changed");
    println!("[tls] https answers and http redirects");

    // ── The MongoDB button, with docker as a stand-in that records what it is asked.
    stub(
        "docker",
        r#"case "$1" in
inspect) [ -f /tmp/stub-container ] ;;
run) echo "$@" > /tmp/stub-run; touch /tmp/stub-container ;;
esac"#,
    );
    let uri = deploy_mongo(app.state(), SID.into(), APP.into()).await.expect("mongo");
    assert!(uri.starts_with("mongodb://app:") && uri.ends_with("@127.0.0.1:27017/shop?authSource=admin"), "{uri}");
    let asked = sh("cat /tmp/stub-run");
    assert!(asked.contains("-p 127.0.0.1:27017:27017") && asked.contains("mongo:7"), "{asked}");
    assert_eq!(deploy_mongo(app.state(), SID.into(), APP.into()).await.expect("again"), uri);
    assert_eq!(sh(&format!("stat -c %a {}/{APP}/shared/mongo.uri", deploy::APPS_DIR)), "600");
    assert!(deploy_config(app.state(), SID.into(), APP.into()).await.expect("config").expect("manifest").config.mongo);
    sh("rm -f /usr/local/bin/docker /usr/local/bin/certbot");
    println!("[mongo] one container, one stored connection string");

    // ── 9. An app that was already there, then a bare process to adopt.
    sh("su - deploy -c 'mkdir -p ~/legacy && cp /srv/servera/apps/shop/current/server/{index.js,package.json} ~/legacy/ \
        && cp -r /srv/servera/apps/shop/current/server/node_modules ~/legacy/ \
        && cd ~/legacy && PORT=5100 pm2 start index.js --name legacy-api >/dev/null && pm2 save >/dev/null \
        && mkdir -p ~/stray && cp -r ~/legacy/. ~/stray/ && cd ~/stray && PORT=5200 setsid nohup node index.js >/dev/null 2>&1 &'");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let legacy = find(&app, "legacy").await;
    assert!(!legacy.managed && legacy.express && legacy.status == "running", "{legacy:#?}");
    assert_eq!((legacy.procs[0].supervisor.as_str(), legacy.procs[0].ports.clone()), ("pm2", vec![5100]));
    control(&app, "pm2", Action::Stop, &["legacy-api"]).await;
    assert_eq!(find(&app, "legacy").await.status, "stopped");

    let stray = find(&app, "stray").await;
    assert_eq!(stray.procs[0].supervisor, "process", "{stray:#?}");
    app_adopt(app.state(), SID.into(), stray.root.clone(), "stray-api".into(), stray.procs[0].pid, stray.procs[0].entry.clone())
        .await
        .expect("adopt");
    tokio::time::sleep(Duration::from_secs(3)).await;
    let adopted = find(&app, "stray").await;
    assert_eq!(adopted.procs.len(), 1, "{adopted:#?}");
    assert_eq!((adopted.procs[0].supervisor.as_str(), adopted.status.as_str()), ("pm2", "running"));
    // It kept the PORT it was started with.
    assert_eq!(adopted.procs[0].ports, vec![5200]);

    // The scan as root sees the same PM2 and names no other user for it.
    let all = apps_scan(app.state(), SID.into(), true).await.expect("scan as root");
    let shop_root = all.apps.iter().find(|a| a.name == APP).expect("shop as root");
    assert_eq!(shop_root.procs[0].user, "", "{shop_root:#?}");

    // ── A checkout that was already there: pull, rebuild and restart it.
    sh("su - deploy -c 'git clone -q /srv/git/shop.git ~/checkout && cd ~/checkout/server && npm install --no-save >/dev/null 2>&1 \
        && PORT=5300 pm2 start index.js --name checkout-api >/dev/null'");
    push("sed -i 's/three-/four-/' server/index.js");
    tokio::time::sleep(Duration::from_secs(2)).await;
    let checkout = find(&app, "checkout").await;
    assert!(!checkout.managed && checkout.git.as_ref().is_some_and(|g| !g.dirty), "{checkout:#?}");
    let dirs: Vec<String> = checkout.parts.iter().map(|p| p.dir.clone()).collect();
    app_update(app.state(), SID.into(), checkout.root.clone(), dirs.clone(), vec!["checkout-api".into()]).await.expect("update");
    let updated = sh("sleep 3; curl -s http://127.0.0.1:5300/api/hello");
    assert!(updated.contains("four-"), "{updated}");
    sh("su - deploy -c 'echo // local >> ~/checkout/server/index.js'");
    let refused = app_update(app.state(), SID.into(), checkout.root.clone(), dirs, vec![]).await.expect_err("local changes");
    assert!(refused.contains("local changes"), "{refused}");
    println!("[update] pulled, rebuilt and restarted; local changes are refused");

    // ── 10. Remove it.
    app_remove(app.state(), SID.into(), APP.into(), true).await.expect("remove");
    assert_eq!(sh(&format!("ls {}", deploy::APPS_DIR)), "");
    assert_eq!(sh("ls /etc/nginx/sites-enabled"), "");
    assert!(!sh("su - deploy -c 'pm2 jlist'").contains("shop-api"));
    println!("[done] every scenario passed");
}

#[test]
#[ignore = "needs the disposable deploy rig: see deploy-rig/Dockerfile"]
fn deploy_rig() {
    let mut ctx = tauri::generate_context!();
    ctx.config_mut().identifier = IDENTIFIER.into();
    ctx.config_mut().app.windows.clear();
    let app = tauri::Builder::default().any_thread().build(ctx).expect("build the window-less test app");
    app.manage(crate::AppState::new());
    let handle = app.handle().clone();
    let data_dir = handle.path().app_data_dir().expect("app data dir");
    assert!(data_dir.ends_with(IDENTIFIER), "refusing to touch {data_dir:?}");

    // The sudo dialog, answered as the user would: yes, with the rig's password.
    let answering = handle.clone();
    handle.listen("sudo-request", move |event| {
        let request: serde_json::Value = serde_json::from_str(event.payload()).expect("sudo-request payload");
        println!("[dialog] {} (root: {})", request["label"].as_str().unwrap_or(""), request["as_root"]);
        let needs = request["needs_password"].as_bool().unwrap_or(false);
        crate::resolve_sudo_request(
            answering.state(),
            request["request_id"].as_str().expect("id").to_string(),
            true,
            needs.then(|| "deploypass".to_string()),
            false,
        );
    });

    let run = std::thread::Builder::new()
        .stack_size(64 * 1024 * 1024)
        .spawn(move || tauri::async_runtime::block_on(scenarios(handle)))
        .expect("spawn");
    let result = run.join();
    let _ = std::fs::remove_dir_all(&data_dir);
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}
