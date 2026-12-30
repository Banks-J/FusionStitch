#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-3.0-only
# Refuses anything in the git index that could be footage or personal data.
# Runs before every commit (see .githooks) and again in CI.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"
fail=0
bad() { echo "privacy check: $1" >&2; fail=1; }

# Only known text formats are allowed, so new kinds of file need a decision.
while IFS= read -r -d '' f; do
  case "$f" in
    LICENSE | Containerfile | .gitignore | .containerignore | .githooks/*) ;;
    *.rs | *.toml | *.lock | *.md | *.yml | *.sh | *.html | *.css | *.js | *.svg) ;;
    *) bad "file type not allowed: $f" ;;
  esac
  size=$(git cat-file -s ":$f")
  [ "$size" -le 300000 ] || bad "file too large ($size bytes): $f"
done < <(git ls-files -z)

if git grep --cached -lI '' >/dev/null; then
  binary=$(comm -23 <(git ls-files | sort) <(git grep --cached -lI '' | sort) || true)
  for f in $binary; do
    [ "$(git cat-file -s ":$f")" -eq 0 ] || bad "binary file: $f"
  done
fi

scan() { # description, pattern
  local hits
  hits=$(git grep --cached -lIiE -e "$2" -- . ':!LICENSE' ':!tools/privacy-check.sh' || true)
  [ -z "$hits" ] || bad "$1 in: $(echo $hits)"
}
scan "email address" '[a-z0-9._%+-]+@[a-z0-9-]+(\.[a-z0-9-]+)*\.(com|net|org|ltd|io|dev|uk|me|co)\b'
scan "home folder path" '(/home/|/Users/|[a-z]:\\users\\)[a-z0-9._-]+'
scan "access token" '(github_pat_|gh[pousr]_)[a-z0-9_]{10,}'

# The account name can change, so it does not belong in the files either.
owner=${GITHUB_REPOSITORY_OWNER:-$(git remote get-url origin 2>/dev/null |
  sed -nE 's#.*github\.com[:/]([^/]+)/.*#\1#p')}
[ -z "$owner" ] || scan "GitHub account name" "$owner"

[ "$fail" -eq 0 ] && echo "privacy check: ok"
exit "$fail"
