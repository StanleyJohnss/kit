# kit port

- `kit port [--hold S]`: a leased free loopback port for a server kit does not start; `kit port --release PORT` ends the lease.
- The port is printed alone, for a script to use; the lease lasts `--hold S` seconds (600 by default, 1 to 86400) and outlives kit, so `kit dev start`, `{port}` in test stages and other `kit port` calls skip the port meanwhile.
- `kit port --release PORT` prints `released PORT`; exit 1 for a port with no lease.

Invocations:

- `kit port`: one number, such as `41234`.
- `kit port --hold 3600`: a long lease for a harness that runs for an hour.

Mistakes:

- Picking 3000, 4321 or 4173 by hand collides between worktrees; lease one. For the project's own dev server use `kit dev start`, which takes the port itself.
- A lease reserves the number only against kit; the server still has to bind it.
