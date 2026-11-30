# Gitea workflows

kit is developed in Gitea, which runs no workflows for it. Gitea Actions reads this folder when it
exists and `.github/workflows` only when it does not, so this folder, with no workflow in it,
keeps `.github/workflows/ci.yml` (the CI of the GitHub copy, docs/public.md) from queueing jobs
that no runner takes and leaving pull requests with pending checks.
