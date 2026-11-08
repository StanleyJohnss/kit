
# kit db query --sqlite on a host: reads the database ARGS names through Python's sqlite3 module
# as kit reads one on its own machine. kit puts `ARGS = """BASE64"""` before this program and
# feeds both to `python3 -I -` on stdin, so no SQL reaches a command line. Python 3.6 or newer.
import base64
import binascii
import json
import sqlite3
import sys
import time
from urllib.parse import quote

ARGS = json.loads(base64.b64decode(ARGS).decode("utf-8"))
# A second before the `timeout`s on the host send SIGINT, so a lock or a long statement ends
# with SQLite's error.
END = time.monotonic() + max(ARGS["seconds"] - 1, 0.5)
QUERY_PRAGMAS = set(ARGS["query_pragmas"])
DENIED_PRAGMAS = set(ARGS["denied_pragmas"])
DENIED_FUNCTIONS = set(ARGS["denied_functions"])
OUT = sys.stdout.buffer
# SQLite's action codes.
PRAGMA, ATTACH, DETACH, FUNCTION = 19, 24, 25, 31


def fail(message):
    OUT.flush()
    sys.stderr.buffer.write(("Error: %s\n" % message).encode("utf-8", "replace"))
    sys.stderr.buffer.flush()
    sys.exit(1)


def allow(action, first, second, database, inner):
    if action in (ATTACH, DETACH):
        return sqlite3.SQLITE_DENY
    if action == PRAGMA:
        name = (first or "").lower()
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
    try:
        db = connect()
    except Exception as error:
        fail(error)
    for number, statement in enumerate(ARGS["statements"], 1):
        try:
            cursor = db.execute(statement)
            if cursor.description is not None:
                line([column[0] for column in cursor.description])
                for row in cursor:
                    line([text(value) for value in row])
        except Exception as error:
            fail("statement %d: %s" % (number, error))
    OUT.flush()


def connect():
    """The connection: read-only, never immutable, query_only on, no attached database, then
    BEGIN, the authorizer and the progress handler."""
    # mode=ro, never immutable: SQLite takes its locks and reads the WAL beside a writer. The
    # path is percent-encoded, so nothing in it reads as a URI parameter.
    uri = "file:" + quote(ARGS["path"], safe="/") + "?mode=ro"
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
