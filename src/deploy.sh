# kit deploy's side on the host, run as `sh -c SCRIPT kit ACTION BASE [ARG...]`. A release is
# a directory BASE/releases/NAME; BASE/current is a link to the live one. A switch is a
# transaction that runs on the host on its own, so nothing depends on the connection once it
# started: BASE/runs/ID.state records its steps, ID.beat its heartbeat, ID.out its output, and
# kit writes its verdict to ID.verdict.
set -eu
action=$1
base=$2
shift 2
runs=$base/runs

# Helpers that the process group of the health checks runs too (see `health`), so they are
# text that this shell evaluates and that group's `sh -c` gets. `say` prints its arguments and
# a newline as they are: dash's echo reads backslashes, and lines carry paths and the output
# of `after`. `lastline` prints the last line on stdin that is not blank.
helpers='
say() { printf "%s\n" "$*"; }

lastline() {
    said=
    while IFS= read -r line || [ -n "$line" ]; do
        case $line in *[![:space:]]*) said=$line ;; esac
    done
    printf "%s" "$said"
}
'
eval "$helpers"

# The release `current` links to, or nothing.
live() {
    target=$(readlink "$base/current" 2>/dev/null) || target=
    printf '%s\n' "${target##*/}"
}

# Points current at release $1 in one rename.
switch() {
    if [ ! -d "$base/releases/$1" ]; then
        say "kit: no release $1 in $base/releases" >&2
        return 1
    fi
    if [ -e "$base/current" ] && [ ! -L "$base/current" ]; then
        say "kit: $base/current is not a link; move it away first" >&2
        return 1
    fi
    rm -f "$base/current.next" || return 1
    ln -s "releases/$1" "$base/current.next" || return 1
    if [ "$(uname)" = Darwin ]; then
        mv -hf "$base/current.next" "$base/current"
    else
        mv -Tf "$base/current.next" "$base/current"
    fi
}

# Runs `after` ($2) in the live release, in a subshell of its own, and in a process group of its
# own made with `setsid`, or else perl's setpgrp; `lock` refuses a host with neither, since
# signals to its `sh -c` alone would leave its children running beside the release switched
# back to. Once it runs past $1 seconds, the group gets SIGTERM, and SIGKILL 3 seconds later,
# and `after` exits 124. What `after` leaves running when it ends in time, such as a server it
# started, stays.
after() (
    if [ -z "$2" ]; then exit 0; fi
    cd "$base/current" || exit 1
    # A background job is no group leader, so either makes its pid the id of a new group.
    if command -v setsid >/dev/null 2>&1; then
        setsid sh -c "$2" &
    else
        perl -e 'setpgrp(0, 0); exec @ARGV' sh -c "$2" &
    fi
    pid=$!
    # A second more, as `date +%s` counts whole seconds.
    end=$(($(date +%s) + $1 + 1))
    while kill -0 "$pid" 2>/dev/null; do
        if [ "$(date +%s)" -ge "$end" ]; then
            kill -TERM "-$pid" 2>/dev/null
            end=$(($(date +%s) + 3))
            while kill -0 "-$pid" 2>/dev/null && [ "$(date +%s)" -lt "$end" ]; do
                sleep 0.2 2>/dev/null || sleep 1
            done
            kill -KILL "-$pid" 2>/dev/null
            wait "$pid"
            exit 124
        fi
        sleep 0.2 2>/dev/null || sleep 1
    done
    wait "$pid"
)

# Renames $1, releases/NAME.partial, to releases/.NAME.partial.dead.PID in one step, then
# removes that as far as it can. An unpack that ssh left running after a stalled upload writes
# on into the renamed directory, and its own rename of NAME.partial to NAME finds nothing, so it
# never puts a release in; what stays of it, the next lock removes. kit stops no process.
bury() {
    if [ ! -e "$1" ]; then return 0; fi
    mv -- "$1" "${1%/*}/.${1##*/}.dead.$$" || return 1
    rm -rf -- "${1%/*}/.${1##*/}.dead.$$" 2>/dev/null || :
}

# Removes release $1, out of the list first, so a delete that fails partway leaves no half
# release. A NAME.partial alone is an upload a signal stopped or one that stalled, whose
# unpack may still run.
remove() {
    dir=$base/releases/$1
    bury "$dir.partial" || return 1
    if [ -e "$dir" ]; then
        mv -- "$dir" "$dir.partial" || return 1
        rm -rf -- "$dir.partial" || return 1
    fi
    rm -f -- "$dir.previous"
}

# Removes the lock when $1 holds it, or whoever holds it without $1. Else it answers `run
# not-ours` and returns 2, but for a lock without an owner yet, which a lock call stopped
# between its two steps may have left: that one stays, and it returns 3.
unlock() {
    if [ $# -gt 0 ]; then
        holder=$(cat "$base/deploy.lock/owner" 2>/dev/null) || holder=
        if [ -d "$base/deploy.lock" ] && [ -z "$holder" ]; then
            say "kit: $base/deploy.lock has no owner yet; left as it is" >&2
            return 3
        elif [ "$holder" != "$1" ]; then
            echo "run not-ours"
            say "kit: $base/deploy.lock is no longer this deploy's; left as it is" >&2
            return 2
        fi
    fi
    rm -rf -- "$base/deploy.lock"
}

# The number of lines in file $1.
lines() {
    count=0
    while IFS= read -r _; do count=$((count + 1)); done <"$1"
    say "$count"
}

# Whether the heartbeat of transaction $1 is fresh at the time $2: the switch rewrites
# ID.beat with the time every 2 seconds, so one 30 seconds old or more means the switch ended,
# or the host stalled that long, as when it was suspended. A beat from the future, after the
# clock went back, counts as fresh.
beating() {
    beat=
    if [ -f "$runs/$1.beat" ]; then read -r beat <"$runs/$1.beat"; fi
    case $beat in '' | *[!0-9]*) return 1 ;; esac
    [ $(($2 - beat)) -lt 30 ]
}

# Whether the parent of transaction $1 saw it end without its last line: the beat is 0.
dead() {
    beat=
    if [ -f "$runs/$1.beat" ]; then read -r beat <"$runs/$1.beat"; fi
    [ "$beat" = 0 ]
}

# Whether the state of transaction $1 has its last line.
finished() {
    if [ ! -f "$runs/$1.state" ]; then return 1; fi
    while IFS= read -r line; do
        case $line in done\ *) return 0 ;; esac
    done <"$runs/$1.state"
    return 1
}

# Whether the transaction $1 still runs: its heartbeat is fresh and its state lacks the last
# line.
running() {
    [ -f "$runs/$1.state" ] && beating "$1" "$(date +%s)" && ! finished "$1"
}

# Names the heartbeat of a transaction that still runs, or fails when none does.
switching() {
    for file in "$runs"/*.state; do
        name=${file##*/}
        name=${name%.state}
        if [ -f "$file" ] && running "$name"; then
            say "$runs/$name.beat"
            return 0
        fi
    done
    return 1
}

# Waits up to $1 seconds or until the file $2 exists; fractions of a second where `sleep`
# takes them.
await() {
    end=$(($(date +%s) + $1))
    while [ ! -e "$2" ] && [ "$(date +%s)" -lt "$end" ]; do
        sleep 0.2 2>/dev/null || sleep 1
    done
}

# The switch as a transaction: ID MODE RELEASE OWNER SECONDS WAIT KEEP AFTER. Switches to
# RELEASE and runs AFTER; once AFTER passed it records `ready` and waits up to WAIT seconds for
# kit's verdict. `ok` keeps RELEASE; `abort`, a failed AFTER or no verdict switches back to the
# release that was live and runs AFTER for it. MODE `deploy` then removes RELEASE, which was
# never good, and after an `ok` keeps KEEP releases (`prune`). An `ok` writes BASE/history. In
# every case the lock goes and the last line of the state is `done OUTCOME LIVE`.
transact() {
    set +e
    id=$1 mode=$2 release=$3 owner=$4 seconds=$5 wait=$6 keep=$7 command=$8
    # Never makes the state again once something removed it: kit takes that as the end.
    note() { if [ -f "$runs/$id.state" ]; then printf '%s\n' "$*" >>"$runs/$id.state"; fi; }
    verdict() { cat "$runs/$id.verdict" 2>/dev/null; }
    # Switches to release $1; its errors go to the output, and the last of them into `why`.
    switched() {
        why=$(switch "$1" 2>&1)
        code=$?
        if [ -n "$why" ]; then printf '%s\n' "$why"; fi
        why=$(printf '%s\n' "$why" | lastline)
        return "$code"
    }
    # Runs `after` and records `$1 CODE LAST`: its exit code and the last line of its output,
    # read from the output's last 4 KiB at most, so a long output costs no more. The output
    # goes to ID.$1, which stays with the run's other files, so what a server an earlier
    # `after` started prints stays out of LAST, and what one this `after` started prints later
    # still reaches `output`. Sets code.
    step() {
        part=$runs/$id.$1
        after "$seconds" "$command" >"$part" 2>&1
        code=$?
        # 0 when something removed it: an error in $((...)) would end the transaction.
        size=$(($(wc -c 2>/dev/null <"$part" || echo 0)))
        from=0
        if [ "$size" -gt 4096 ]; then from=$((size - 4096)); fi
        said=$(tail -c "+$((from + 1))" "$part" 2>/dev/null | lastline)
        note "$1 $code${said:+ $said}"
    }
    discard() {
        if [ "$mode" = deploy ]; then
            if remove "$release"; then note "removed $release"; else note "remove-failed $release"; fi
        fi
    }
    previous=$(live)
    word=
    if [ "$(verdict)" = abort ]; then
        note "verdict abort"
        discard
        outcome=unchanged
    elif ! switched "$release"; then
        note "switch-failed${why:+ $why}"
        discard
        outcome=unchanged
    else
        note "switched $previous"
        step after
        if [ "$code" = 0 ]; then
            note ready
            await "$wait" "$runs/$id.verdict"
            word=$(verdict)
            note "verdict ${word:-none}"
        fi
        if [ "$word" = ok ]; then
            outcome=kept
            chronicle
            if [ "$mode" = deploy ]; then prune; fi
            record
        elif [ -z "$previous" ] || [ "$previous" = "$release" ]; then
            outcome=stays
        elif switched "$previous"; then
            note "back $previous"
            step back-after
            discard
            outcome=rolled-back
        else
            note "back-failed $previous${why:+ $why}"
            outcome=failed
        fi
    fi
    # A lock that is no longer this deploy's is another's, or someone removed it: it stays.
    unlock "$owner" >/dev/null
    case $? in
    0) ;;
    2 | 3) note "unlock-not-ours" ;;
    *) note "unlock-failed" ;;
    esac
    note "done $outcome $(live)"
}

# Whether $1 is a release directory kit named: the UTC time of the deploy, then the commit.
# They sort by the time in any locale, and other directories in releases/ stay out of prune,
# list and rollback.
named() {
    case ${1##*/} in
    *.partial | *[!A-Za-z0-9._-]*) return 1 ;;
    [0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]T[0-9][0-9][0-9][0-9][0-9][0-9]Z-?*) [ -d "$1" ] ;;
    *) return 1 ;;
    esac
}

# Whether $1 names a release kit named that exists.
known() {
    case $1 in '' | */*) return 1 ;; esac
    named "$base/releases/$1"
}

# BASE/history holds the releases that went live and were not rolled back from, oldest first,
# one per line: its last line is the release kit last left live, and the line before it the one
# a bare rollback goes back to. Prints the lines that name a release that exists; a history
# that cannot be read counts as none.
recorded() {
    if [ ! -f "$base/history" ]; then return 0; fi
    if [ ! -r "$base/history" ]; then
        say "kit: $base/history cannot be read; taken as none" >&2
        return 0
    fi
    while IFS= read -r name || [ -n "$name" ]; do
        if known "$name"; then say "$name"; fi
    done <"$base/history"
}

# Sets hist, space-joined (names have no spaces), to the history after the switch from
# $previous to $release that kit kept. A history whose last line is not $previous, as with no
# file, or after a switch by hand or by an older kit, starts again from the chain of
# releases/NAME.previous back from $previous. Then a deploy appends RELEASE. A rollback cuts the
# lines after the last RELEASE, the live one among them, or appends RELEASE when the history
# lacks it, so the live release stays the one a bare rollback goes back to.
chronicle() {
    hist= last=
    for name in $(recorded); do hist="$hist $name" last=$name; done
    if [ "$last" != "$previous" ]; then
        hist= name=$previous
        while known "$name"; do
            case " $hist " in *" $name "*) break ;; esac
            hist=" $name$hist"
            older=
            if [ -f "$base/releases/$name.previous" ]; then
                read -r older <"$base/releases/$name.previous" || :
            fi
            name=$older
        done
    fi
    case "$mode $hist " in
    rollback\ *" $release "*)
        cut= kept=
        for name in $hist; do
            cut="$cut $name"
            if [ "$name" = "$release" ]; then kept=$cut; fi
        done
        hist=$kept
        ;;
    *) hist="$hist $release" ;;
    esac
}

# Writes hist to BASE/history in one rename, without the releases a prune removed.
record() {
    for name in $hist; do
        if known "$name"; then say "$name"; fi
    done >"$base/history.next" && mv -f -- "$base/history.next" "$base/history" ||
        note "history-failed"
}

# Keeps $keep releases, never fewer than $release and $previous, the one live before, picked in
# this order: those two, the history newest first, then the other releases newest first. The
# rest go, oldest first.
prune() {
    newest=
    for dir in "$base"/releases/*; do
        if named "$dir"; then newest="${dir##*/} $newest"; fi
    done
    back=
    for name in $hist; do back="$name $back"; done
    picked=" " count=0
    for name in "$release" "$previous"; do
        case $picked in *" $name "*) continue ;; esac
        if known "$name"; then picked="$picked$name " count=$((count + 1)); fi
    done
    for name in $back $newest; do
        if [ "$count" -ge "$keep" ]; then break; fi
        case $picked in *" $name "*) continue ;; esac
        picked="$picked$name " count=$((count + 1))
    done
    for dir in "$base"/releases/*; do
        name=${dir##*/}
        case $picked in *" $name "*) continue ;; esac
        if ! named "$dir"; then continue; fi
        if remove "$name"; then note "pruned $name"; else note "prune-failed $name"; fi
    done
}

case $action in
unpack) # NAME [SHARED...], with a .tar.gz on stdin. A release never shows half unpacked under
    # its name. Each SHARED path of the release is a link to BASE/shared/SHARED.
    name=$1
    shift
    for path; do
        if [ ! -e "$base/shared/$path" ]; then
            say "kit: $base/shared/$path is missing; create it on the host first" >&2
            exit 1
        fi
    done
    mkdir -p "$base/releases"
    cd "$base/releases"
    if [ -e "$name" ]; then
        say "kit: $base/releases/$name exists" >&2
        exit 1
    fi
    rm -rf -- "$name.partial"
    mkdir -- "$name.partial"
    if ! tar -xzf - -C "$name.partial"; then
        rm -rf -- "$name.partial"
        exit 1
    fi
    # Inside the directory, so the links go into it even when a removal renamed it meanwhile
    # (`bury`), and nothing makes NAME.partial again.
    cd -- "$name.partial"
    for path; do
        # A link the release holds on the way could point the removal outside it.
        dir=$path
        while dir=$(dirname -- "$dir") && [ "$dir" != . ]; do
            if [ -L "$dir" ]; then
                say "kit: $base/releases/$name/$dir is a link; shared $path cannot go in it" >&2
                exit 1
            fi
        done
        rm -rf -- "$path"
        mkdir -p -- "$(dirname -- "$path")"
        ln -s -- "$base/shared/$path" "$path"
    done
    cd "$base/releases"
    # A NAME.partial that a removal renamed is gone under this name: then nothing goes in.
    if [ ! -d "$name.partial" ] || ! mv -- "$name.partial" "$name"; then
        say "kit: $base/releases/$name.partial was removed during the upload" >&2
        exit 1
    fi
    # The release live before this one, which a bare rollback goes back to when the history
    # does not say, as on a host an older kit deployed to.
    live >"$name.previous"
    ;;
start) # ID MODE RELEASE OWNER SECONDS WAIT KEEP AFTER: starts `transact` detached from the
    # connection: HUP ignored, as nohup does, stdin from /dev/null and output to ID.out; then
    # `run started` once its first heartbeat is there.
    if [ "$(cat "$base/deploy.lock/owner" 2>/dev/null)" != "$4" ]; then
        say "kit: $base/deploy.lock is not this deploy's" >&2
        exit 1
    fi
    mkdir -p "$runs"
    # Earlier runs' files go, but for the newest run's, which its kit may still read, and those
    # of a run that still goes on. Files of this ID go too.
    newest=
    for file in "$runs"/*.state; do
        if [ -f "$file" ]; then newest=${file##*/}; fi
    done
    for file in "$runs"/*; do
        name=${file##*/}
        name=${name%%.*}
        if [ "$name" != "$1" ] && { [ "$name.state" = "$newest" ] || running "$name"; }; then
            continue
        fi
        rm -f -- "$file"
    done
    # Without the state `status` answers `run none`: nothing started.
    : >>"$runs/$1.state"
    # The heartbeat comes first; then this subshell, the transaction's parent, rewrites it every
    # 2 seconds while the transaction lives and its state is there, so the beat stops when
    # either dies. A transaction that ended without its last line leaves the beat 0, which
    # `status` answers as `run ended`.
    (
        trap '' HUP
        beat() {
            if [ -n "${2-}" ]; then echo "$2"; else date +%s; fi >"$runs/$1.beat.next" &&
                mv -f -- "$runs/$1.beat.next" "$runs/$1.beat"
        }
        beat "$1"
        transact "$@" &
        switch=$!
        # A sleep that fails, killed or short of a fork, must not end the beat.
        while :; do
            sleep 2 || :
            [ -f "$runs/$1.state" ] && kill -0 "$switch" 2>/dev/null || break
            beat "$1" || :
        done
        wait "$switch" || :
        if [ -f "$runs/$1.state" ] && ! finished "$1"; then beat "$1" 0 || :; fi
    ) </dev/null >"$runs/$1.out" 2>&1 &
    child=$!
    while [ ! -s "$runs/$1.beat" ] && kill -0 "$child" 2>/dev/null; do
        sleep 0.2 2>/dev/null || sleep 1
    done
    if [ ! -s "$runs/$1.beat" ]; then
        # Without the state `status` answers `run none`, so kit takes it as not started.
        rm -f -- "$runs/$1.state" "$runs/$1.beat.next"
        say "kit: the switch did not start; see $runs/$1.out" >&2
        exit 1
    fi
    echo "run started"
    ;;
status) # ID SECONDS SEEN: the state once it has more than SEEN lines, or after SECONDS; then,
    # without the last line, `run gone` when the heartbeat is stale, or `run unknown` when there
    # is none, as when start stopped before the transaction's first beat; `run none` when
    # nothing started. Answers have a prefix, since a login script on the host may print lines
    # of its own.
    state=$runs/$1.state
    if [ ! -f "$state" ]; then
        echo "run none"
        exit 0
    fi
    # Also while the beat is stale: a host that stalled may go on, and kit keeps asking.
    end=$(($(date +%s) + $2))
    while [ "$(date +%s)" -lt "$end" ] && [ "$(lines "$state")" -le "$3" ] && ! dead "$1"; do
        sleep 0.2 2>/dev/null || sleep 1
    done
    # Asked before the state is read, so a transaction that ended has written all of it.
    running=1
    beating "$1" "$(date +%s)" || running=
    finished=
    while IFS= read -r line; do
        say "state $line"
        case $line in done\ *) finished=1 ;; esac
    done <"$state"
    if [ -n "$finished" ] || [ -n "$running" ]; then
        :
    elif dead "$1"; then
        echo "run ended"
    elif [ -f "$runs/$1.beat" ]; then
        echo "run gone"
    else
        echo "run unknown"
    fi
    ;;
output) # ID: the transaction's output, then each `after`'s as it is now, which a process it
    # started may still add to; exits 3 when it is gone, which a later run removes.
    if [ ! -f "$runs/$1.out" ]; then exit 3; fi
    cat -- "$runs/$1.out"
    for step in after back-after; do
        part=$runs/$1.$step
        if [ ! -s "$part" ]; then continue; fi
        # A header on a line of its own: a process `after` started may still be writing, so
        # the end of what cat sent cannot be read back.
        echo
        say "== kit deploy $step output"
        cat -- "$part"
    done
    ;;
verdict) # ID WORD: `ok` or `abort` for the transaction ID, in one rename.
    printf '%s\n' "$2" >"$runs/$1.verdict.next"
    mv -f -- "$runs/$1.verdict.next" "$runs/$1.verdict"
    ;;
health) # SECONDS IP ca|- URL HOST::IP: [URL HOST::IP: ...]: asks each URL with curl, all at
    # once, connecting to IP for HOST on any port (--connect-to), every 0.2 s until it answers
    # with a 2xx status or the SECONDS they share pass. Answers `health URL answered CODE`, or
    # `health URL` and the last status or curl's error, for each URL as its check ends, in any
    # order, then `checked` once every check ended; exits 1 when one failed. Each line is one
    # short printf, one write to the pipe, so lines never mix, and kit keeps those that came
    # before a cut. kit passes each URL as the url crate writes it, percent-encoded without
    # spaces, so a line stays whole. An answer from another address than IP, through a proxy
    # on the host or after a redirect to another host, fails that URL at once. With `ca`, the
    # PEM on stdin goes to a temporary file for curl's --cacert, removed when the check ends.
    # A second more, as `date +%s` counts whole seconds.
    end=$(($(date +%s) + $1 + 1)) pin=$2 ca= group=
    trap 'if [ -n "$ca" ]; then rm -f -- "$ca"; fi' EXIT
    # Ends the checks and their curl at once. They run in a process group of their own, which
    # this shell made (below), led by `$!`, unset before; the leader goes first, by its pid, so
    # one that has not made the group yet makes none, then the group. This shell signals no
    # other group, ignores the signals from then on and removes the CA file as it exits.
    stop() {
        trap '' HUP INT TERM PIPE
        if [ -n "${!:-}" ]; then
            kill -TERM "$!" 2>/dev/null || :
            if [ -n "$group" ]; then kill -TERM "-$!" 2>/dev/null || :; fi
        fi
        exit 1
    }
    trap stop HUP INT TERM PIPE
    if [ "$3" = ca ] &&
        { ! ca=$(mktemp "${TMPDIR:-/tmp}/kit-health-ca.XXXXXX") || ! cat >"$ca"; }; then
        shift 3
        while [ $# -ge 2 ]; do
            say "health $1 writing the CA file in ${TMPDIR:-/tmp} failed"
            shift 2
        done
        say checked
        exit 1
    fi
    shift 3
    # The checks, run by `sh -c` as END PIN CA URL HOST::IP: [URL HOST::IP: ...]: each in a
    # subshell of its own that prints its line as it ends, then `checked` once all ended; exits
    # 1 when one failed.
    checks='
set -eu
end=$1 pin=$2 ca=$3
shift 3

# The port of the http(s) URL $1, else the port of its scheme.
port_of() {
    authority=${1#*://}
    authority=${authority%%[/?#]*}
    authority=${authority##*@}
    case $authority in
    *\]:* | [!\[]*:*) say "${authority##*:}" ;;
    *) case $1 in https:*) say 443 ;; *) say 80 ;; esac ;;
    esac
}

# Asks URL $1 through `--connect-to` $2 until it answers or the end, and says what it saw.
ask() {
    url=$1
    set -- -sS -L --max-redirs 10 -o /dev/null --connect-to "$2"
    set -- "$@" -w "%{http_code} %{remote_ip} %{remote_port} %{url_effective}"
    if [ -n "$ca" ]; then set -- "$@" --cacert "$ca"; fi
    while :; do
        left=$((end - $(date +%s)))
        if [ "$left" -lt 1 ]; then left=1; fi
        # -w writes the status, the address and port reached and the last URL, after any
        # error.
        got=$(curl "$@" --max-time "$left" "$url" 2>&1) || :
        last=$(printf "%s\n" "$got" | tail -n 1)
        code=${last%% *} last=${last#* }
        reached=${last%% *} last=${last#* }
        port=${last%% *} final=${last#* }
        # A proxy on the host, even on the pinned loopback IP, listens on a port of its own.
        case $code in [1-9][0-9][0-9])
            if [ "$reached" != "$pin" ] || [ "$port" != "$(port_of "$final")" ]; then
                open=
                say "health $url curl reached $reached port $port, not the pinned IP (a proxy on the host, or a redirect to another host)"
                return 1
            fi
            ;;
        esac
        case $code in
        2[0-9][0-9])
            open=
            say "health $url answered $code"
            return 0
            ;;
        [1-9][0-9][0-9]) seen="status $code" ;;
        *)
            # The error line of curl, `curl: (N) ...`; advice lines may follow it.
            seen=$(printf "%s\n" "$got" | sed -n "/^curl: (/p" | lastline)
            if [ -z "$seen" ]; then seen=$(printf "%s\n" "$got" | sed "\$d" | lastline); fi
            ;;
        esac
        if [ "$(date +%s)" -ge "$end" ]; then
            open=
            say "health $url ${seen:-no answer}"
            return 1
        fi
        sleep 0.2 2>/dev/null || sleep 1
    done
}

# A check that ends without its line, on an error or a signal, says so on its way out, so
# each URL gets a line.
ended() {
    if [ -n "$open" ]; then say "health $open the check ended without a result"; fi
}

# ask for URL $1 through $2.
check() {
    open=$1
    trap ended EXIT
    trap "exit 1" HUP TERM
    ask "$1" "$2"
}

pids= failed=0
while [ $# -ge 2 ]; do
    check "$1" "$2" &
    pids="$pids $!"
    shift 2
done
for pid in $pids; do
    wait "$pid" || failed=1
done
say checked
exit "$failed"
'
    # The group is made with `setsid`, or else perl's setpgrp, the way `after` makes its own.
    # Without either the checks run in the group of this shell, and a signal leaves them to run
    # to their end.
    if command -v setsid >/dev/null 2>&1; then
        group=setsid
        setsid sh -c "$helpers$checks" kit "$end" "$pin" "$ca" "$@" &
    elif command -v perl >/dev/null 2>&1; then
        group=perl
        perl -e 'setpgrp(0, 0); exec @ARGV' sh -c "$helpers$checks" kit "$end" "$pin" "$ca" "$@" &
    else
        sh -c "$helpers$checks" kit "$end" "$pin" "$ca" "$@" &
    fi
    # While the checks run, an empty line about once a second, which kit skips. Once kit ends
    # the call, on a signal or at its bound, and its ssh with it, the first line after fails,
    # with SIGPIPE or a write error, and ends the checks at once: sshd sends no SIGHUP to a
    # call without a terminal.
    beat=
    while kill -0 "$!" 2>/dev/null; do
        now=$(date +%s)
        if [ "$now" != "$beat" ]; then
            beat=$now
            say "" 2>/dev/null || stop
        fi
        sleep 0.2 2>/dev/null || sleep 1
    done
    # The checks ended: a signal now ends this shell alone.
    trap 'exit 1' HUP INT TERM PIPE
    failed=0
    wait "$!" || failed=1
    exit "$failed"
    ;;
lock) # OWNER [after] [curl]: takes BASE/deploy.lock, so one deploy or rollback at a time
    # changes the host, and removes the .partial directories that an interrupted upload or
    # removal left. Answers `live NAME`, under the lock when it takes it, and also when it
    # refuses it, when whoever holds the lock may still change it. With `after`, a host that
    # cannot stop `after` past --timeout refuses with 3 before it takes the lock; with `curl`,
    # so does a host without curl for the pinned health check.
    for need in "${2-}" "${3-}"; do
        case $need in
        after)
            if ! command -v setsid >/dev/null 2>&1 && ! command -v perl >/dev/null 2>&1; then
                say "live $(live)"
                say "refuse no-setsid"
                say "kit: after needs setsid or perl on the host to stop it past --timeout" >&2
                exit 3
            fi
            ;;
        curl)
            # --connect-to came with curl 7.49.
            version=
            if command -v curl >/dev/null 2>&1; then
                version=$(curl --version 2>/dev/null | sed -n '1s/^curl \([0-9][0-9]*\.[0-9][0-9]*\).*/\1/p')
            fi
            major=${version%%.*} minor=${version#*.}
            if [ -z "$version" ] || [ "$major" -lt 7 ] ||
                { [ "$major" -eq 7 ] && [ "$minor" -lt 49 ]; }; then
                say "live $(live)"
                say "refuse no-curl"
                say "kit: health_resolve needs curl 7.49 or newer on the host, which asks the health URL there; it has ${version:+curl }${version:-none}" >&2
                exit 3
            fi
            ;;
        esac
    done
    mkdir -p "$base/releases"
    if ! error=$(mkdir -- "$base/deploy.lock" 2>&1); then
        say "live $(live)"
        if [ -d "$base/deploy.lock" ]; then
            owner=$(cat "$base/deploy.lock/owner" 2>/dev/null) || owner=
            if beat=$(switching); then
                say "kit: $base is locked by the switch ${owner:-a deploy} started, which still runs and lets the lock go when it ends; if no switch runs, as when the clock went back, remove $beat and run kit deploy unlock" >&2
            else
                say "kit: $base is locked by ${owner:-a deploy that is starting}; if it is gone, run kit deploy unlock" >&2
            fi
        else
            say "kit: $error" >&2
        fi
        exit 1
    fi
    if ! printf '%s\n' "$1" >"$base/deploy.lock/owner"; then
        rm -rf -- "$base/deploy.lock"
        exit 1
    fi
    say "live $(live)"
    # A leftover that cannot go, such as files the app wrote as another user, must not stop
    # every deploy and rollback: `list` skips it.
    # An unpack that ssh left running may still fill one, so each is renamed out of its way
    # first (`bury`); then what earlier removals left goes.
    for dir in "$base"/releases/*.partial; do
        if [ -e "$dir" ]; then bury "$dir" || :; fi
    done
    rm -rf -- "$base"/releases/*.partial "$base"/releases/.*.partial.dead.* ||
        say "kit: a releases/*.partial or releases/.*.partial.dead.* stays; remove it on the host" >&2
    ;;
unlock) # [OWNER]; without OWNER never while a switch runs, which lets the lock go itself.
    if [ $# -eq 0 ] && beat=$(switching); then
        say "kit: a switch still runs, its heartbeat $beat is fresh, and lets the lock go when it ends; left as it is. If no switch runs, as when the clock went back, remove that file and run kit deploy unlock again" >&2
        exit 1
    fi
    unlock "$@"
    ;;
list) # The live release, the history and every release kit named, one per line with a prefix,
    # since a login script on the host may print lines of its own.
    current=$(live)
    say "live $current"
    if [ -n "$current" ] && [ -f "$base/releases/$current.previous" ]; then
        say "before $(cat "$base/releases/$current.previous")"
    fi
    for name in $(recorded); do say "history $name"; done
    for dir in "$base"/releases/*; do
        if named "$dir"; then say "release ${dir##*/}"; fi
    done
    ;;
remove) # NAME...: never the live one.
    current=$(live)
    for name; do
        case $name in '' | .* | */*)
            say "kit: $name is not a release name" >&2
            exit 2
            ;;
        esac
        if [ "$name" = "$current" ]; then
            say "kit: $name is live; not removed" >&2
            exit 1
        fi
        remove "$name"
    done
    ;;
*)
    say "kit: unknown action $action" >&2
    exit 2
    ;;
esac
