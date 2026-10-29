# kit deploy's side on the host, run as `sh -c SCRIPT kit ACTION BASE [ARG...]`. A release is
# a directory BASE/releases/NAME; BASE/current is a link to the live one.
set -eu
action=$1
base=$2
shift 2

# The release `current` links to, or nothing.
live() {
    target=$(readlink "$base/current" 2>/dev/null) || target=
    printf '%s\n' "${target##*/}"
}

case $action in
unpack) # NAME, with a .tar.gz on stdin. A release never shows half unpacked under its name.
    mkdir -p "$base/releases"
    cd "$base/releases"
    if [ -e "$1" ]; then
        echo "kit: $base/releases/$1 exists" >&2
        exit 1
    fi
    rm -rf -- "$1.partial"
    mkdir -- "$1.partial"
    if ! tar -xzf - -C "$1.partial"; then
        rm -rf -- "$1.partial"
        exit 1
    fi
    mv -- "$1.partial" "$1"
    # The release live before this one, which a rollback goes back to.
    live >"$1.previous"
    ;;
switch) # NAME: points current at the release in one rename.
    cd "$base"
    if [ ! -d "releases/$1" ]; then
        echo "kit: no release $1 in $base/releases" >&2
        exit 1
    fi
    if [ -e current ] && [ ! -L current ]; then
        echo "kit: $base/current is not a link; move it away first" >&2
        exit 1
    fi
    previous=$(live)
    rm -f current.next
    ln -s "releases/$1" current.next
    if [ "$(uname)" = Darwin ]; then mv -hf current.next current; else mv -Tf current.next current; fi
    # kit reads this line to know the switch happened.
    echo "switched $previous"
    ;;
after) # COMMAND: runs it in the live release.
    cd "$base/current"
    sh -c "$1" >&2
    ;;
list) # The live release and every release, one per line with a prefix, since a login
    # script on the host may print lines of its own.
    current=$(live)
    echo "live $current"
    if [ -n "$current" ] && [ -f "$base/releases/$current.previous" ]; then
        echo "before $(cat "$base/releases/$current.previous")"
    fi
    for dir in "$base"/releases/*; do
        case $dir in *.partial) continue ;; esac
        if [ -d "$dir" ]; then echo "release ${dir##*/}"; fi
    done
    ;;
remove) # NAME...: never the live one.
    current=$(live)
    for name; do
        case $name in '' | .* | */*)
            echo "kit: $name is not a release name" >&2
            exit 2
            ;;
        esac
        if [ "$name" = "$current" ]; then
            echo "kit: $name is live; not removed" >&2
            exit 1
        fi
        # Out of the list first, so a delete that fails partway leaves no half release.
        dir=$base/releases/$name
        if [ -e "$dir" ]; then
            rm -rf -- "$dir.partial"
            mv -- "$dir" "$dir.partial"
            rm -rf -- "$dir.partial"
        fi
        rm -f -- "$dir.previous"
    done
    ;;
*)
    echo "kit: unknown action $action" >&2
    exit 2
    ;;
esac
