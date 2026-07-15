#!/usr/bin/env bash
# prevent-plaintext-secrets.sh
# Checks staged files for common secret patterns that shouldn't be committed.
set -euo pipefail

PATTERNS=(
  'sk-[a-zA-Z0-9_\-]{20,}'              # OpenAI-style keys (sk-proj-, sk-ant-, etc.)
  'key[=:]["'\'' ]?[a-zA-Z0-9_\-]{32,}' # generic key= assignments
  'token[=:]["'\'' ]?[a-zA-Z0-9_\-]{20,}' # generic token= assignments
  'password[=:]["'\'' ]?[^\s"'\'' ]{8,}'  # password assignments
  'secret[=:]["'\'' ]?[a-zA-Z0-9_\-]{20,}' # secret assignments
  'Bearer [a-zA-Z0-9_\-\.]{20,}'        # Bearer tokens
  'xox[bpasr]-[a-zA-Z0-9\-]{10,}'       # Slack tokens
  'ghp_[a-zA-Z0-9]{36}'                 # GitHub PATs
  'gho_[a-zA-Z0-9]{36}'                 # GitHub OAuth
  'github_pat_[a-zA-Z0-9_]{22,}'        # GitHub fine-grained PATs
  'AKIA[0-9A-Z]{16}'                    # AWS access keys
  'AIza[0-9A-Za-z_\-]{35}'              # Google API keys
)

staged=$(git diff --cached --name-only --diff-filter=ACMR)

if [ -z "$staged" ]; then
  exit 0
fi

found=0
for file in $staged; do
  case "$file" in
    *.age) continue ;;
    *.png|*.jpg|*.jpeg|*.gif|*.ico|*.woff|*.woff2|*.ttf|*.eot) continue ;;
  esac

  content=$(git show ":${file}" 2>/dev/null) || continue

  for pattern in "${PATTERNS[@]}"; do
    if echo "$content" | grep -qE "$pattern"; then
      echo "SECRET DETECTED in ${file}: pattern '${pattern}'"
      found=1
    fi
  done
done

if [ "$found" -ne 0 ]; then
  echo ""
  echo "Possible plaintext secrets found. Either:"
  echo "  1. Move the secret to an env var or config file (gitignored)"
  echo "  2. If false positive, add to .gitleaks.toml allowlist"
  exit 1
fi

exit 0
