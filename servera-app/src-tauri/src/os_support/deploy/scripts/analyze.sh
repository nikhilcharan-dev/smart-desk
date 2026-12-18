# $1 repository, $2 branch, $3 deploy key (may not exist). Shallow-clones into a
# temporary directory and prints what analyze.rs needs.
export LC_ALL=C GIT_TERMINAL_PROMPT=0
SSH_OPTS="-o StrictHostKeyChecking=accept-new -o BatchMode=yes"
if [ -f "$3" ]; then SSH_OPTS="-i $3 -o IdentitiesOnly=yes $SSH_OPTS"; fi
export GIT_SSH_COMMAND="ssh $SSH_OPTS"
command -v git >/dev/null || { echo "git is not installed on the server" >&2; exit 127; }
t=$(mktemp -d) || exit 1
trap 'rm -rf "$t"' EXIT
git clone --quiet --depth 1 --branch "$2" -- "$1" "$t/r" || exit 1
cd "$t/r" || exit 1
mark() { printf '\n##SERVERA:%s\n' "$*"; }
find . -maxdepth 3 -name package.json -not -path '*/node_modules/*' | head -n 30 | while IFS= read -r pj; do
  d=${pj#./}; d=${d%package.json}; d=${d%/}
  mark "pkg${d:+ $d}"
  head -c 30000 "$pj"
  mark "info${d:+ $d}"
  for l in package-lock.json yarn.lock pnpm-lock.yaml; do
    [ -f "${d:-.}/$l" ] && echo "lock=$l"
  done
  for x in .env.example .env.sample .env.template env.example; do
    [ -f "${d:-.}/$x" ] && grep -E '^[[:space:]]*(export[[:space:]]+)?[A-Za-z_][A-Za-z0-9_]*=' "${d:-.}/$x" | tr -d '\r' | sed -E 's/^[[:space:]]*(export[[:space:]]+)?/example=/'
  done
done
mark refs
grep -rHoE '(process\.env|import\.meta\.env)\.[A-Z][A-Z0-9_]*' --include='*.js' --include='*.jsx' --include='*.ts' \
  --include='*.tsx' --include='*.mjs' --include='*.cjs' --exclude-dir=node_modules --exclude-dir=dist \
  --exclude-dir=build --exclude-dir=.git . 2>/dev/null | sort -u | head -n 1000
mark head
git log -1 --format='%h %s'
