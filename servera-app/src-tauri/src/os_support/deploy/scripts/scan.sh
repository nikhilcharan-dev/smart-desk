# Read-only survey of the Node apps on this host. Sections start with a marker
# line; detect.rs parses them. Runs as the login user, or as root when the user
# asks to see every account's PM2.
export LC_ALL=C
export NVM_DIR="${NVM_DIR:-$HOME/.nvm}"
if [ -s "$NVM_DIR/nvm.sh" ]; then . "$NVM_DIR/nvm.sh" >/dev/null 2>&1 || true; fi

mark() { printf '\n##SERVERA:%s\n' "$*"; }
me=$(id -un)
apps_dir=/srv/servera/apps

mark meta
echo "user=$me"
echo "uptime=$(cut -d' ' -f1 /proc/uptime)"
echo "now=$(date +%s)"

mark tree
ps -eo pid=,ppid= 2>/dev/null

mark ports
ss -tlnpH 2>/dev/null

# ---- PM2. Asked only where a daemon already runs: `pm2 jlist` starts one.
cwds=""
while read -r owner home; do
  [ -n "$home" ] || continue
  out=""
  if [ "$owner" = "$me" ]; then
    out=$(PM2_HOME="$home" pm2 jlist 2>/dev/null)
  elif [ "$(id -u)" = 0 ]; then
    out=$(runuser -u "$owner" -- bash -c '
      h=$(getent passwd "$(id -un)" | cut -d: -f6); export HOME="$h" NVM_DIR="$h/.nvm" PM2_HOME="$1"
      [ -s "$NVM_DIR/nvm.sh" ] && . "$NVM_DIR/nvm.sh" >/dev/null 2>&1
      pm2 jlist' servera "$home" 2>/dev/null)
  else
    mark "pm2other $owner"
    continue
  fi
  mark "pm2 $owner"
  printf '%s\n' "$out"
  cwds="$cwds
$(printf '%s' "$out" | grep -o '"pm_cwd":"[^"]*"' | cut -d'"' -f4)"
done < <(ps -eo user:64=,args= 2>/dev/null | sed -n 's/^\([^ ]*\) *PM2 v[0-9][^(]*God Daemon (\(.*\)).*$/\1 \2/p')

# ---- systemd units somebody wrote for a Node program.
if [ -d /run/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
  for f in /etc/systemd/system/*.service; do
    [ -f "$f" ] || continue
    u=${f##*/}
    case "$u" in pm2-*) continue ;; esac
    grep -qE '^ExecStart=.*(node|npm|yarn|pnpm)([ /]|$)' "$f" 2>/dev/null || continue
    mark systemd
    systemctl show "$u" --no-pager -p Id -p WorkingDirectory -p ActiveState -p SubState -p MainPID \
      -p ActiveEnterTimestampMonotonic -p NRestarts -p UnitFileState -p MemoryCurrent -p User 2>/dev/null
    cwds="$cwds
$(systemctl show "$u" -p WorkingDirectory --value 2>/dev/null)"
  done
fi

# ---- Docker containers. Their environment is parsed out of this and dropped.
if command -v docker >/dev/null 2>&1; then
  if ids=$(docker ps -aq 2>/dev/null); then
    if [ -n "$ids" ]; then mark docker; docker inspect --format '{{json .}}' $ids 2>/dev/null; fi
  else
    mark dockerdenied
  fi
fi

# ---- Node processes, supervised or not.
mark procs
for d in /proc/[0-9]*; do
  comm=$(cat "$d/comm" 2>/dev/null) || continue
  case "$comm" in node|nodejs|node\ *|npm|npm\ *) ;; *) continue ;; esac
  pid=${d#/proc/}
  cwd=$(readlink "$d/cwd" 2>/dev/null) || continue
  set -- $(ps -o etimes=,rss=,user:64= -p "$pid" 2>/dev/null)
  args=$(tr '\0\t\n' '   ' < "$d/cmdline" 2>/dev/null)
  grep -qaE '(docker|containerd|kubepods)' "$d/cgroup" 2>/dev/null && [ ! -f /.dockerenv ] && continue
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' "$pid" "${1:-0}" "${2:-0}" "${3:-}" "$cwd" "$args"
  cwds="$cwds
$cwd"
done

# ---- package.json files: on disk, plus wherever something runs from.
found=$(find / -maxdepth 6 \( -path /proc -o -path /sys -o -path /dev -o -path /run -o -path /boot -o -path /snap \
  -o -path /usr -o -path /tmp -o -path /var/tmp -o -path /var/lib -o -path /var/cache -o -path /var/log -o -path "$apps_dir" \
  -o -name node_modules -o -name .git -o -name .nvm -o -name .npm -o -name .pm2 -o -name .cache -o -name .config \
  -o -name .local -o -name '.*-server' \) -prune -o -type f -name package.json -print 2>/dev/null | head -n 200)
running=$(printf '%s\n' "$cwds" | while read -r c; do
  while [ -n "$c" ] && [ "$c" != / ]; do
    if [ -f "$c/package.json" ]; then echo "$c/package.json"; break; fi
    c=${c%/*}
  done
done)

gitc() { git -c safe.directory='*' -C "$@" 2>/dev/null; }
roots=""
while read -r pj; do
  [ -n "$pj" ] || continue
  dir=${pj%/package.json}
  [ -n "$dir" ] || dir=/
  case "$dir" in "$apps_dir"/*) continue ;; esac
  mark "pkg $dir"
  head -c 30000 "$pj" 2>/dev/null
  mark "info $dir"
  for e in "$dir"/.env "$dir"/.env.*; do
    [ -f "$e" ] || continue
    case "$e" in *.example|*.sample|*.template|*.bak*) continue ;; esac
    echo "env=$e"
  done
  top=$(gitc "$dir" rev-parse --show-toplevel)
  if [ -n "$top" ]; then
    echo "git=$top"
    roots="$roots
$top"
  fi
done < <(printf '%s\n%s\n' "$found" "$running" | sort -u)

while read -r top; do
  [ -n "$top" ] || continue
  mark "git $top"
  echo "branch=$(gitc "$top" rev-parse --abbrev-ref HEAD)"
  echo "sha=$(gitc "$top" rev-parse --short HEAD)"
  echo "remote=$(gitc "$top" remote get-url origin)"
  [ -n "$(gitc "$top" status --porcelain | head -n 1)" ] && echo "dirty=1"
  [ -d "$top/.github/workflows" ] && echo "ci=1"
done < <(printf '%s\n' "$roots" | sort -u)

# ---- Apps deployed from here.
for m in "$apps_dir"/*/app.json; do
  [ -f "$m" ] || continue
  d=${m%/app.json}
  mark "manifest ${d##*/}"
  head -c 30000 "$m" 2>/dev/null
  mark "mstate ${d##*/}"
  echo "sha=$(cat "$d/current.sha" 2>/dev/null)"
  echo "status=$(cut -f1 "$d/deploy.status" 2>/dev/null)"
  for e in "$d"/shared/*.env; do [ -f "$e" ] && echo "env=$e"; done
  grep -qsE '"(mongoose|mongodb)"[[:space:]]*:' "$d"/current/package.json "$d"/current/*/package.json \
    "$d"/current/*/*/package.json && echo "mongo=1"
done

# ---- nginx, for domains.
for f in /etc/nginx/sites-enabled/* /etc/nginx/conf.d/*.conf; do
  [ -f "$f" ] || continue
  mark "nginx $f"
  head -c 30000 "$f" 2>/dev/null
done
true
