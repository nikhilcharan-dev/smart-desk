# Body of an app's deploy.sh. pipeline.rs writes the settings and the per-service
# functions (link_env, build_all, start_services, stop_services, health,
# ports_free) above this. It runs detached, so losing the SSH connection or
# closing the app does not stop a deploy.
export NVM_DIR="${NVM_DIR:-$HOME/.nvm}"
if [ -s "$NVM_DIR/nvm.sh" ]; then . "$NVM_DIR/nvm.sh" >/dev/null 2>&1 || true; fi

cd "$APP" || exit 1
MODE="${1:-deploy}"
# Cron hands a script next to no PATH. Use the one the last deploy from the app
# had, which finds Node wherever it is installed.
if [ "$MODE" = --if-changed ] && [ -f deploy.path ]; then PATH="$PATH:$(cat deploy.path)"; else echo "$PATH" > deploy.path; fi
export PATH="$PATH:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"
export GIT_TERMINAL_PROMPT=0
SSH_OPTS="-o StrictHostKeyChecking=accept-new -o BatchMode=yes"
if [ -f "$APP/keys/deploy" ]; then SSH_OPTS="-i $APP/keys/deploy -o IdentitiesOnly=yes $SSH_OPTS"; fi
export GIT_SSH_COMMAND="ssh $SSH_OPTS"

# Descriptor 9 holds the lock. Anything that may leave a daemon behind (pm2) is
# run with 9>&-, or the daemon would keep the lock for ever.
exec 9>"$APP/deploy.lock"
if ! flock -n 9; then echo "Another deploy of this app is running"; exit 9; fi

fetch() {
  if [ ! -d repo/.git ]; then
    rm -rf repo
    git clone --quiet --no-checkout -- "$REPO" repo || return 1
  fi
  git -C repo remote set-url origin "$REPO" && git -C repo fetch --quiet --prune origin "$BRANCH"
}

# The auto-deploy timer: do nothing unless the branch moved.
if [ "$MODE" = --if-changed ]; then
  fetch >/dev/null 2>&1 || exit 1
  [ "$(git -C repo rev-parse FETCH_HEAD)" = "$(cat attempted.sha 2>/dev/null)" ] && exit 0
fi

mkdir -p logs releases
LOG="logs/deploy-$(date +%Y%m%d-%H%M%S).log"
: > "$LOG"
ln -sfn "${LOG#logs/}" logs/latest.log
exec >>"$LOG" 2>&1
ls -1t logs/deploy-*.log 2>/dev/null | tail -n +11 | xargs -r rm -f

STEP=start
RELEASE=""
status() { printf '%s\t%s\t%s\t%s\n' "$1" "$(date +%s)" "$STEP" "$RELEASE" > deploy.status; }
step() { STEP="$1"; echo; echo "==> $1"; status running; }
fail() { echo; echo "!! Failed: $*"; status failed; exit 1; }

run_in() {
  echo "+ $2"
  ( cd "$REL/$1" && bash -e -o pipefail -c "$2" )
}

link_one() {
  [ -f "$1" ] && [ -d "$REL/$2" ] && ln -sfn "$1" "$REL/$2/.env"
  return 0
}

switch_to() { ln -sfn "$1" current.tmp && mv -Tf current.tmp current; }

check_port() {
  local code i ok=0
  for i in $(seq 1 45); do
    code=$(curl -s -o /dev/null -w '%{http_code}' --max-time 3 "http://127.0.0.1:$1$2")
    case "$code" in
      000|5??) ok=0; sleep 1 ;;
      # Twice in a row: a server that answers once and crashes does not count.
      *) ok=$((ok + 1)); if [ "$ok" -ge 2 ]; then echo "$3 answers on port $1 (HTTP $code)"; return 0; fi; sleep 3 ;;
    esac
  done
  echo "$3 did not answer on port $1"
  return 1
}

check_static() {
  if [ -f "$REL/$1/index.html" ]; then echo "$2: index.html is there"; return 0; fi
  echo "$2: the build produced no $1/index.html"
  return 1
}

port_free() {
  if ss -tln 2>/dev/null | awk '{print $4}' | grep -qE "[:.]$1\$"; then
    echo "Port $1 is already in use by something else"
    return 1
  fi
}

activate() {
  switch_to "releases/$RELEASE" && start_services
}

if [ "$MODE" = --rollback ]; then
  RELEASE="$2"
  REL="$APP/releases/$RELEASE"
  [ -d "$REL" ] || fail "release $RELEASE is gone"
  PREV=$(readlink current || true)
  step "roll back to $RELEASE"
  activate || fail "could not start release $RELEASE"
  step "health check"
  if ! health; then
    [ -n "$PREV" ] && switch_to "$PREV" && start_services
    fail "release $RELEASE is not healthy; the previous one is back"
  fi
  pm2_save
  STEP=done; status succeeded
  echo; echo "Rolled back to $RELEASE"
  exit 0
fi

step "fetch $BRANCH"
fetch || fail "git could not fetch $BRANCH from the repository"
SHA=$(git -C repo rev-parse FETCH_HEAD)
echo "$SHA" > attempted.sha
git -C repo log -1 --format='%h %an: %s' "$SHA"

RELEASE="$(date +%Y%m%d%H%M%S)-${SHA:0:7}"
REL="$APP/releases/$RELEASE"
step "release $RELEASE"
mkdir -p "$REL" || fail "cannot create $REL"
git -C repo archive "$SHA" | tar -x -C "$REL" || fail "could not unpack the commit"

link_env
build_all
chmod -R a+rX "$REL"

PREV=$(readlink current || true)
[ -n "$PREV" ] || ports_free || fail "choose another port"

step "start"
started=1
activate || started=0
step "health check"
if [ "$started" = 0 ] || ! health; then
  show_logs
  if [ -n "$PREV" ]; then
    echo "Putting the previous release back"
    switch_to "$PREV" && start_services
  else
    stop_services
    rm -f current
  fi
  rm -rf "$REL"
  fail "the new release did not come up"
fi

pm2_save
echo "$SHA" > current.sha
ls -1 releases | sort -r | tail -n +4 | while read -r old; do
  [ "releases/$old" = "$(readlink current)" ] || rm -rf "releases/$old"
done
STEP=done; status succeeded
echo; echo "Deployed $RELEASE"
