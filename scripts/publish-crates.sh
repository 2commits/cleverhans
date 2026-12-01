#!/usr/bin/env bash
# Publishes the workspace crates to crates.io in dependency order,
# resiliently:
#
# - skips any crate whose current version is already on the registry, so
#   a partially-failed release can simply be re-run
# - waits out crates.io's new-crate rate limit (429: burst of a few new
#   names, then ~1 per 10 minutes) instead of dying mid-release
#
# Used by .github/workflows/release.yml; runs locally too (needs
# CARGO_REGISTRY_TOKEN or `cargo login`).
#
#   scripts/publish-crates.sh --check-order   # CI: the order below is valid
set -euo pipefail

cd "$(dirname "$0")/.."

# Dependency order: every crate only depends on ones before it. That
# includes dev-dependencies: one that carries a version (`workspace = true`
# does) must already be on crates.io when `cargo publish` packages the crate.
CRATES=(
  cleverhans-core
  cleverhans-ws-core
  cleverhans-ws
  cleverhans-webhook
  cleverhans-conformance
  cleverhans-http
  cleverhans-llm-anthropic
  cleverhans-llm-ollama
  cleverhans-llm-openai
  cleverhans-evals
  cleverhans-codegen
  cleverhans
  cleverhans-serve
)

# Fails when a publishable workspace crate is missing from CRATES, or when a
# crate depends (normal, build, or versioned dev) on one listed after it.
check_order() {
  cargo metadata --format-version 1 --no-deps \
    | python3 -c '
import json, sys
order = sys.argv[1:]
meta = json.load(sys.stdin)
members = {p["name"]: p for p in meta["packages"]}
publishable = {n for n, p in members.items() if p.get("publish") != []}
problems = [f"{n} is publishable but not in CRATES" for n in sorted(publishable - set(order))]
problems += [f"{n} is in CRATES but not publishable" for n in order if n not in publishable]
for i, name in enumerate(order):
    for dep in members.get(name, {}).get("dependencies", []):
        dev_without_version = dep.get("kind") == "dev" and dep.get("req") == "*"
        needed = dep["name"]
        if needed in members and not dev_without_version and needed not in order[:i]:
            problems.append(f"{name} needs {needed} published first")
for p in problems:
    print("publish order: " + p, file=sys.stderr)
sys.exit(1 if problems else 0)
' "${CRATES[@]}"
}

if [ "${1:-}" = "--check-order" ]; then
  check_order
  echo "publish order ok (${#CRATES[@]} crates)"
  exit 0
fi
check_order

VERSION="$(grep -m1 '^version = ' Cargo.toml | cut -d'"' -f2)"
echo "publishing workspace version $VERSION"

published() {
  # Sparse index path for names >= 4 chars: {first2}/{next2}/{name}.
  local name="$1"
  curl -fsL "https://index.crates.io/${name:0:2}/${name:2:2}/${name}" 2>/dev/null \
    | grep -q "\"vers\":\"${VERSION}\""
}

for crate in "${CRATES[@]}"; do
  if published "$crate"; then
    echo "== $crate@$VERSION already on crates.io — skipping"
    continue
  fi
  attempt=1
  while true; do
    echo "== publishing $crate@$VERSION (attempt $attempt)"
    if cargo publish -p "$crate" 2>&1 | tee /tmp/cargo-publish.log; then
      break
    fi
    if grep -q '429 Too Many Requests' /tmp/cargo-publish.log && [ "$attempt" -lt 8 ]; then
      echo "== rate limited — sleeping 10.5 minutes before retrying $crate"
      sleep 630
      attempt=$((attempt + 1))
    else
      echo "== $crate failed for a non-rate-limit reason (or too many attempts)" >&2
      exit 1
    fi
  done
done

echo "all crates published at $VERSION"
