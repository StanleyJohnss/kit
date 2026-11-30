# Gitea workflows

This folder holds no workflow on purpose. Gitea Actions reads `.gitea/workflows` when it exists
and `.github/workflows` only when it does not, so a Gitea server that hosts this repository does
not queue the jobs of `.github/workflows/ci.yml`, which are written for GitHub's runners.
