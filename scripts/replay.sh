#!/usr/bin/env bash
# Replays release-plan over a repository's last releases, and prints its answers beside what the repository did.
# docs/trial.md has the results. It reads a clone, and works in a second one below $4: nothing is fetched or pushed.
#
#   scripts/replay.sh <clone> <root> <tag format> <new directory> [<releases>] [<changelog, from the root>]
#
# A release is a tag in the format whose manifest names the default branch's package; the last ones are the newest by
# date. For each, the commit that set its version is checked out with only the tags older than that commit. There
# `push`, `pr` and `scope` compare it with its first parent, and `push` asks for the changelog's entry too. Then `tag`
# and `push` run at the tagged commit with every tag. Last, `push` judges the default branch's other changes to the
# manifest since the oldest of those releases.
# RELEASE_PLAN names the binary, `release-plan` by default.
set -euo pipefail

# The paths are made absolute: the script works in the second clone from here on.
absolute() { (unset CDPATH && cd -- "$1" && pwd); }
clone=$(absolute "$1") root=$2 format=$3 work=$4 count=${5:-20} changelog=${6:-}
rp=${RELEASE_PLAN:-release-plan}
case $rp in */*) rp=$(absolute "$(dirname -- "$rp")")/${rp##*/} ;; esac
export GIT_LFS_SKIP_SMUDGE=1 GIT_CONFIG_GLOBAL=/dev/null
manifest=Cargo.toml
[ "$root" = . ] || manifest=$root/Cargo.toml

mkdir -- "$work" # Refuses a directory that is already there.
work=$(absolute "$work")
git clone --quiet --shared --no-checkout "$clone" "$work/repo"
cd "$work/repo"
# The tags are deleted and put back below, so they are kept here: name, object, date.
git for-each-ref --sort=-creatordate --format='%(refname) %(objectname) %(creatordate:unix)' refs/tags >"$work/tags"

# The version in a commit's manifest, read without release-plan.
version_at() {
  { git show "$1:$manifest" 2>/dev/null || true; } |
    awk -F'"' '/^\[/ { on = ($0 ~ /^\[(workspace\.)?package\]/) } on && /^version *= *"/ { print $2; exit }'
}

# The package a commit's manifest names.
name_at() {
  { git show "$1:$manifest" 2>/dev/null || true; } |
    awk -F'"' '/^\[/ { on = ($0 == "[package]") } on && /^name *= *"/ { print $2; exit }'
}

# tags_before <seconds>: only the tags older than that. 0 is every tag.
tags_before() {
  git for-each-ref --format='delete %(refname)' refs/tags | git update-ref --stdin
  awk -v at="$1" 'at == 0 || $3 < at { print "create", $1, $2 }' "$work/tags" | git update-ref --stdin
}

# answer <arguments>: the mode, or the exit code and the error's last line.
answer() {
  local out code=0
  out=$("$rp" --root "$root" "$@" 2>"$work/err") || code=$?
  if [ "$code" = 0 ]; then
    printf '%s\n' "$out" | awk -F= '/^(mode|only)=/ { a = $2 } /^why=/ && a != "release" && a != "dry-run" { a = a ": " substr($0, 5) } END { print a }' | tr -d '\n'
  else
    printf 'exit %s: %s' "$code" "$(tr '\n' ' ' <"$work/err")"
  fi
}

prefix=${format%%\{version\}*} suffix=${format#*\{version\}}
printf 'tag\tcommit\tfrom\tpush\tpr\tscope\tpush --changelog\ttag at the tag\tpush at the tag\n'
head=$(git -C "$clone" rev-parse HEAD)
package=$(name_at "$head")
seen=0
while read -r ref _ _ && [ "$seen" -lt "$count" ]; do
  tag=${ref#refs/tags/}
  version=${tag#"$prefix"}
  version=${version%"$suffix"}
  [ "$prefix$version$suffix" = "$tag" ] || continue
  [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$ ]] || continue
  # A repository can hold another project's history and tags, as gitoxide has imara-diff's v0.2.0.
  tagged=$(name_at "$ref")
  if [ "$tagged" != "$package" ]; then
    printf '%s: left out, its manifest names "%s", not "%s"\n' "$tag" "$tagged" "$package" >&2
    continue
  fi
  seen=$((seen + 1))
  # The newest commit on the tag's first-parent line that set the version.
  set_by=
  for c in $(git rev-list --first-parent "$ref" -- "$manifest"); do
    [ "$(version_at "$c")" = "$version" ] || break
    if [ "$(version_at "$c^1")" != "$version" ]; then
      set_by=$c
      break
    fi
  done
  if [ -z "$set_by" ]; then
    tags_before 0
    git checkout --quiet --force --detach "$ref"
    printf '%s\tnone: the tagged manifest says %s\t\t\t\t\t\t%s\n' "$tag" "$(version_at "$ref")" "$(answer tag --tag-format "$format" "$tag")"
    continue
  fi
  tags_before "$(git show --no-patch --format=%ct "$set_by")"
  git checkout --quiet --force --detach "$set_by"
  push=$(answer push --tag-format "$format" --before "$set_by^1")
  pr=$(answer pr --tag-format "$format" --branch topic --base "$set_by^1")
  scope=$(answer scope --base "$set_by^1" --head "$set_by")
  log=-
  [ -z "$changelog" ] || log=$(answer push --tag-format "$format" --before "$set_by^1" --changelog "$changelog")
  from=$(version_at "$set_by^1")
  tags_before 0
  git checkout --quiet --force --detach "$ref"
  printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\t%s\n' "$tag" "$(git rev-parse --short=10 "$set_by")" "$from" "$push" "$pr" "$scope" \
    "$log" "$(answer tag --tag-format "$format" "$tag")" "$(answer push --tag-format "$format" --before "$ref^1")"
done <"$work/tags"

# The other way round: versions the default branch had since the oldest of those releases, and never got a tag.
git for-each-ref --format='%(refname:lstrip=2)' refs/tags >"$work/names"
same=0 skipped=0
for c in $(git rev-list --first-parent --since="$(git show --no-patch --format=%cI "${set_by:-$head}")" "$head" -- "$manifest"); do
  new=$(version_at "$c") old=$(version_at "$c^1")
  # A raise that got its tag is a release above.
  if [ "$new" != "$old" ] && grep -qxF "$prefix$new$suffix" "$work/names"; then continue; fi
  tags_before "$(git show --no-patch --format=%ct "$c")"
  git checkout --quiet --force --detach "$c"
  push=$(answer push --tag-format "$format" --before "$c^1")
  if [ "$new" = "$old" ]; then
    same=$((same + 1))
    case $push in skip:*) skipped=$((skipped + 1)); continue ;; esac
  fi
  printf 'no tag for %s\t%s\t%s\t%s\n' "$new" "$(git rev-parse --short=10 "$c")" "$old" "$push"
done
printf 'manifest changes that kept the version\t%s\tskip\t%s\n' "$same" "$skipped"
