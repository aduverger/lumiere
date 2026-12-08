#!/usr/bin/env bash
set -euo pipefail

PACKAGE="@aduverger/pi-lumiere"
NPM_REGISTRY="${NPM_REGISTRY:-https://registry.npmjs.org/}"
VERSION="${1:-}"
NPM_TAG="${2:-latest}"

if [[ -z "$VERSION" ]]; then
  echo "Usage: $0 <version> [npm_tag]" >&2
  exit 1
fi

node -e 'if (!/^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-[0-9A-Za-z.-]+)?(?:\+[0-9A-Za-z.-]+)?$/.test(process.argv[1])) { console.error("VERSION must be an explicit semantic version"); process.exit(1); }' "$VERSION"

if [[ "$VERSION" == *-* && "$NPM_TAG" == "latest" ]]; then
  echo "Prereleases require NPM_TAG other than latest" >&2
  exit 1
fi

REPO_ROOT="$(git rev-parse --show-toplevel)"
PKG_DIR="$REPO_ROOT/pi-extension"
TAG_NAME="pi-v$VERSION"

cd "$REPO_ROOT"

if [[ "$(git branch --show-current)" != "main" ]]; then
  echo "Releases must run from main" >&2
  exit 1
fi

if [[ -n "$(git status --porcelain)" ]]; then
  echo "Working tree must be clean" >&2
  exit 1
fi

git fetch --prune --tags origin main
if [[ "$(git rev-parse HEAD)" != "$(git rev-parse origin/main)" ]]; then
  echo "main must match origin/main" >&2
  exit 1
fi

npm whoami --registry="$NPM_REGISTRY" >/dev/null

if git rev-parse -q --verify "refs/tags/$TAG_NAME" >/dev/null; then
  echo "Git tag $TAG_NAME already exists" >&2
  exit 1
fi

if npm view "$PACKAGE@$VERSION" version --registry="$NPM_REGISTRY" >/dev/null 2>&1; then
  echo "$PACKAGE@$VERSION already exists" >&2
  exit 1
fi

cd "$PKG_DIR"
CURRENT_VERSION="$(node -p 'JSON.parse(require("node:fs").readFileSync("package.json", "utf8")).version')"
if [[ "$CURRENT_VERSION" != "$VERSION" ]]; then
  npm version "$VERSION" --no-git-tag-version
fi
npm run check
npm run pack:check

cd "$REPO_ROOT"
git add pi-extension/package.json pi-extension/package-lock.json
if ! git diff --cached --quiet; then
  git commit -m "chore(pi-extension): release $VERSION"
  git push origin main
fi

cd "$PKG_DIR"
npm publish --access public --tag "$NPM_TAG" --registry="$NPM_REGISTRY"

attempt=0
until [[ "$(npm view "$PACKAGE@$VERSION" version --registry="$NPM_REGISTRY" --prefer-online 2>/dev/null || true)" == "$VERSION" ]]; do
  attempt=$((attempt + 1))
  if [[ "$attempt" -ge 61 ]]; then
    echo "Published version was not visible in the registry after 10 minutes" >&2
    exit 1
  fi
  sleep 10
done

cd "$REPO_ROOT"
git tag -a "$TAG_NAME" -m "$PACKAGE $VERSION"
git push origin "$TAG_NAME"

echo "Released $PACKAGE@$VERSION with npm tag $NPM_TAG (git tag $TAG_NAME)"
