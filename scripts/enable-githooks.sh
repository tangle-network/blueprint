#!/usr/bin/env sh
# Turn on this repo's Git hooks after install. CI and a machine that already
# names global hooks stay as they are. A failed core.hooksPath write warns and
# leaves install successful, so a missing hook setup is visible.
set -eu

if [ -n "${CI:-}" ]; then
  exit 0
fi

if ! git rev-parse --is-inside-work-tree >/dev/null 2>&1; then
  exit 0
fi

if git config --global core.hooksPath >/dev/null 2>&1; then
  exit 0
fi

if git config core.hooksPath .githooks; then
  exit 0
fi

printf 'prepare: could not set core.hooksPath to .githooks. Local Git hooks are off. Run: git config core.hooksPath .githooks\n' >&2
exit 0
