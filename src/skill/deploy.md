# kit deploy

- `kit deploy`: publishes HEAD to `[deploy]` as a release, kept only when kit's health check passes, else switched back, even when kit dies; only the owner runs it.
- `kit deploy rollback [RELEASE]`: the same switch back to an older release; only the owner runs it.
- `kit deploy unlock`: removes the lock of a deploy stopped before its switch or of a switch that ended without a result; refuses while a switch runs.
- `kit deploy list`: the releases on the host and the live one.
