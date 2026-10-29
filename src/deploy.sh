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
unpack) # NAME [SHARED...], with a .tar.gz on stdin. A release never shows half unpacked under
    # its name. Each SHARED path of the release is a link to BASE/shared/SHARED.
    name=$1
    shift
    for path; do
        if [ ! -e "$base/shared/$path" ]; then
            echo "kit: $base/shared/$path is missing; create it on the host first" >&2
            exit 1
        fi
    done
    mkdir -p "$base/releases"
    cd "$base/releases"
    if [ -e "$name" ]; then
        echo "kit: $base/releases/$name exists" >&2
        exit 1
    fi
    rm -rf -- "$name.partial"
    mkdir -- "$name.partial"
    if ! tar -xzf - -C "$name.partial"; then
        rm -rf -- "$name.partial"
        exit 1
    fi
    for path; do
        # A link the release holds on the way could point the removal outside it.
        dir=$name.partial/$path
        while dir=$(dirname -- "$dir") && [ "$dir" != "$name.partial" ]; do
            if [ -L "$dir" ]; then
                echo "kit: $base/releases/$name/${dir#*/} is a link; shared $path cannot go in it" >&2
                exit 1
            fi
        done
        rm -rf -- "$name.partial/$path"
        mkdir -p -- "$(dirname -- "$name.partial/$path")"
        ln -s -- "$base/shared/$path" "$name.partial/$path"
    done
    mv -- "$name.partial" "$name"
    # The release live before this one, which a rollback goes back to.
    live >"$name.previous"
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
after) # SECONDS COMMAND: runs COMMAND in the live release; `timeout`, where the host has it,
    # stops it after SECONDS, and the call then exits 124.
    cd "$base/current"
    if ! command -v timeout >/dev/null 2>&1; then
        exec sh -c "$2" >&2
    fi
    start=$(date +%s)
    code=0
    if timeout --version >/dev/null 2>&1; then
        # GNU's: SIGTERM to the command's process group, SIGKILL 3 seconds later.
        timeout -k 3 "$1" sh -c "$2" >&2 || code=$?
    else
        # BusyBox's: SIGTERM to `sh -c` alone, which leaves its 143 rather than 124.
        timeout "$1" sh -c "$2" >&2 || code=$?
    fi
    case $code in 124 | 137 | 143)
        if [ $(($(date +%s) - start)) -ge "$1" ]; then exit 124; fi
        ;;
    esac
    exit "$code"
    ;;
lock) # OWNER: takes BASE/deploy.lock, so one deploy or rollback at a time changes the host,
    # and removes the .partial directories that an interrupted upload or removal left.
    mkdir -p "$base/releases"
    if ! error=$(mkdir -- "$base/deploy.lock" 2>&1); then
        if [ -d "$base/deploy.lock" ]; then
            owner=$(cat "$base/deploy.lock/owner" 2>/dev/null) || owner=
            echo "kit: $base is locked by ${owner:-a deploy that is starting}; if it is gone, run kit deploy unlock" >&2
        else
            echo "kit: $error" >&2
        fi
        exit 1
    fi
    if ! printf '%s\n' "$1" >"$base/deploy.lock/owner"; then
        rm -rf -- "$base/deploy.lock"
        exit 1
    fi
    # A leftover that cannot go, such as files the app wrote as another user, must not stop
    # every deploy and rollback: `list` skips it.
    rm -rf -- "$base"/releases/*.partial || echo "kit: a releases/*.partial stays; remove it on the host" >&2
    ;;
unlock) # [OWNER]: removes the lock when OWNER holds it, or whoever holds it without OWNER.
    if [ $# -gt 0 ] && [ "$(cat "$base/deploy.lock/owner" 2>/dev/null)" != "$1" ]; then
        echo "kit: $base/deploy.lock is no longer this deploy's; left as it is" >&2
        exit 1
    fi
    rm -rf -- "$base/deploy.lock"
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
        # Out of the list first, so a delete that fails partway leaves no half release. A
        # NAME.partial alone is an upload a signal stopped.
        dir=$base/releases/$name
        rm -rf -- "$dir.partial"
        if [ -e "$dir" ]; then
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
