
# kit db query --sqlite on a host: reads the database ARGS names through Python's sqlite3 module
# as kit reads one on its own machine. kit puts `ARGS = """BASE64"""` before this program and
# feeds both to `python3 -I -` on stdin, so no SQL reaches a command line. Python 3.6 or newer.
import base64
import binascii
import json
import os
import sqlite3
import stat
import sys
import time
from urllib.parse import quote

ARGS = json.loads(base64.b64decode(ARGS).decode("utf-8"))
# A second before the `timeout`s on the host send SIGINT, so a lock or a long statement ends
# with SQLite's error. Each statement's lock wait ends there too.
END = time.monotonic() + max(ARGS["seconds"] - 1, 0.5)
QUERY_PRAGMAS = set(ARGS["query_pragmas"])
DENIED_PRAGMAS = set(ARGS["denied_pragmas"])
DENIED_FUNCTIONS = set(ARGS["denied_functions"])
OUT = sys.stdout.buffer
# SQLite's action codes.
PRAGMA, ATTACH, DETACH, FUNCTION = 19, 24, 25, 31
# The exits kit reads besides 1: the path is missing, not a file or unreadable; SQLite is older
# than 3.8.0; the statement stopped at END, as `timeout` exits at its limit.
PATH_EXIT, OLD_EXIT, TIMEOUT_EXIT = 66, 69, 124
# True while kit's own PRAGMA busy_timeout is prepared, which the authorizer then lets pass.
OWN = [False]


def fail(message, code=1):
    OUT.flush()
    sys.stderr.buffer.write(("Error: %s\n" % message).encode("utf-8", "replace"))
    sys.stderr.buffer.flush()
    sys.exit(code)


def allow(action, first, second, database, inner):
    if action in (ATTACH, DETACH):
        return sqlite3.SQLITE_DENY
    if action == PRAGMA:
        name = (first or "").lower()
        if OWN[0] and name == "busy_timeout":
            return sqlite3.SQLITE_OK
        if name in DENIED_PRAGMAS or (second is not None and name not in QUERY_PRAGMAS):
            return sqlite3.SQLITE_DENY
    if action == FUNCTION and (second or "").lower() in DENIED_FUNCTIONS:
        return sqlite3.SQLITE_DENY
    return sqlite3.SQLITE_OK


def text(value):
    if value is None:
        return ""
    if isinstance(value, bytes):
        return "\\x" + binascii.hexlify(value).decode("ascii")
    if isinstance(value, float):
        return repr(value)
    return str(value)


def line(values):
    OUT.write(("\t".join(values) + "\n").encode("utf-8", "replace"))


def main():
    if sqlite3.sqlite_version_info < (3, 8, 0):
        fail("the host's SQLite %s is older than 3.8.0, which kit needs for query_only"
             % sqlite3.sqlite_version, OLD_EXIT)
    check(ARGS["path"])
    try:
        db = connect()
    except Exception as error:
        fail(error)
    for number, statement in enumerate(ARGS["statements"], 1):
        try:
            # The lock wait ends at END, however long the statements before took.
            wait = max(int((END - time.monotonic()) * 1000), 1)
            OWN[0] = True
            try:
                db.execute("PRAGMA busy_timeout = %d" % wait)
            finally:
                OWN[0] = False
            cursor = db.execute(statement)
            if cursor.description is not None:
                line([column[0] for column in cursor.description])
                for row in cursor:
                    line([text(value) for value in row])
        except Exception as error:
            if time.monotonic() >= END and "database is locked" not in str(error):
                fail("statement %d: stopped at the end of --timeout" % number, TIMEOUT_EXIT)
            fail("statement %d: %s" % (number, error))
    OUT.flush()


def check(path):
    """Fails with PATH_EXIT, as kit on its own machine exits 2, when the path is missing, not a
    file or unreadable."""
    try:
        if not stat.S_ISREG(os.stat(path).st_mode):
            fail("%s: not a file" % path, PATH_EXIT)
        open(path, "rb").close()
    except OSError as error:
        fail("%s: %s (os error %d)" % (path, error.strerror, error.errno), PATH_EXIT)


def connect():
    """The connection: read-only, never immutable, query_only on, no attached database, then
    BEGIN, the authorizer and the progress handler."""
    # mode=ro, never immutable: SQLite takes its locks and reads the WAL beside a writer. The
    # path is percent-encoded, so nothing in it reads as a URI parameter, and follows an empty
    # authority, so one that starts with // does not read as a host.
    uri = "file://" + quote(ARGS["path"], safe="/") + "?mode=ro"
    db = sqlite3.connect(uri, uri=True, timeout=max(END - time.monotonic(), 0.001),
                         isolation_level=None)
    db.text_factory = lambda raw: raw.decode("utf-8", "replace")
    db.execute("PRAGMA query_only=1")
    if db.execute("PRAGMA query_only").fetchone()[0] != 1:
        fail("query_only did not take")
    if hasattr(db, "setlimit"):
        db.setlimit(sqlite3.SQLITE_LIMIT_ATTACHED, 0)
    db.execute("BEGIN")
    db.set_authorizer(allow)
    db.set_progress_handler(lambda: 1 if time.monotonic() >= END else 0, 1000)
    return db


try:
    main()
except KeyboardInterrupt:
    fail("stopped by SIGINT")
