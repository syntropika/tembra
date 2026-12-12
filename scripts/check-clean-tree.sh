#!/bin/sh
set -eu

# Show new files even when status.showUntrackedFiles is disabled.
changes=$(git status --porcelain --untracked-files=normal)
if [ -n "$changes" ]; then
    printf 'The checks changed the tree:\n%s\n' "$changes" >&2
    exit 1
fi
