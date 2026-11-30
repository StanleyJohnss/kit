# Measured

Two measurements stand behind the numbers in the README: a count of what agents did by hand
before and after kit, and an A/B run of the same tasks with and without it. Both are small, and
this page says what each one does not show.

## Adoption: two weeks before and two weeks after

The count compares 2026-10-15 to 2026-10-29, before the rules and the kit skill sent agents to
kit, with 2026-10-29 to 2026-11-12. It reads the transcripts of every project except kit's own,
on the maintainer's Mac and on `box`, the Linux dev server, with `kit sessions cmds --match REGEX
--since 14d --all` and `kit sessions scripts`. Each machine is compared with itself.

| Row | Mac before | Mac after | box before | box after |
|---|---:|---:|---:|---:|
| kit, every command | 5 | 5,719 | 24 | 7,380 |
| Raw Gitea API calls (`tea api`) | 637 | 84 (−87%) | 3,158 | 24 (−99%) |
| `tea` pull request, issue and comment calls | 137 | 14 (−90%) | 277 | 20 (−93%) |
| `git worktree add` and `remove` | 234 | 15 (−94%) | 597 | 31 (−95%) |
| `sed -i` and `perl -i` edits | 352 | 57 (−84%) | 2,156 | 596 (−72%) |
| `sleep` | 169 | 26 (−85%) | 937 | 161 (−83%) |
| `pkill` | 32 | 3 (−91%) | 137 | 15 (−89%) |
| `ssh` | 2,990 | 372 (−88%) | 1,291 | 28 (−98%) |
| `ffmpeg` and `ffprobe` | 61 | 9 (−85%) | 212 | 55 (−74%) |
| `convert`, `magick` and `sips` | 38 | 32 (−16%) | 1,026 | 6 (−99%) |
| Scratch scripts for screenshots and layout | 29 | 22 (−24%) | 563 | 70 (−88%) |
| Scratch scripts for Gitea | 4 | 7 | 119 | 17 (−86%) |
| Scratch scripts that edit files | 27 | 16 (−41%) | 414 | 149 (−64%) |
| Shell calls, all projects | 27,200 | 18,978 (−30%) | 109,603 | 70,359 (−36%) |

What it does not show:

- The last row is not a saving of 30%: box had about ten working days in the second window, so
  part of the drop is less work. The rows above it fall far more than the volume of work did.
- Calls are counted, not tokens or time.
- The rules that send agents to kit changed once inside the second window, on 2026-11-05.

Run the same count on your own transcripts with `kit sessions gaps --all --since 14d`.

## A/B run: the same tasks with and without kit

On 2026-12-01 eight tasks ran in two arms, twice each: 30 runs, every one a fresh Claude Code
subagent on Claude Sonnet 5.5 on a Mac. One arm was told that kit is installed, the other that
it is not and that node, npx with Playwright's browsers, ImageMagick, ffmpeg, `tea`, python3,
curl and sed are. Each task has an answer that is checked: a file tree, an image, a video's frame
count, a number.

| Task | Processed tokens | Turns | Wall time | Right answers, without kit / with kit |
|---|---:|---:|---:|---|
| Screenshots of two pages at two widths and the 390 px overflow | −33% | −36% | −49% | 2/2, 2/2 |
| Rename one identifier across 13 files, all or nothing | −11% | −11% | −15% | 2/2, 2/2 |
| Read an issue and the last three merged pull requests from Gitea | +43% | +33% | +49% | 2/2, 2/2 |
| Start a slow server on a free port, wait, read a value, stop it | +73% | +57% | +28% | 2/2, 2/2 |
| Count `git commit` commands in the project's transcripts | −32% | −23% | −48% | 1/2, 2/2 |
| Find and fix four 390 px overflows on an eight-page site | +2% | −9% | −19% | 2/2, 2/2 |
| Render a three-second HTML scene to a 90-frame MP4 | −26% | −28% | −46% | 2/2, 2/2 |
| **Seven tasks together** | **−9%** | **−11%** | **−26%** | **13/14, 14/14** |

Processed tokens are input, cache writes, cache reads and output added up, from
`kit sessions cost --by agent`: 2,060,482 without kit and 1,873,045 with it. Wall time is 234.8 s
against 172.7 s.

What it does not show:

- The eighth task (a contact sheet, the difference box of two images and a WebP under 60,000
  bytes) is left out of the totals. Its size limit cannot be met on the noisy fixture by quality
  alone with ImageMagick, so the arm without kit spent 260 s and 353 s blurring the image against
  60 s with kit. That measures the fixture.
- Every run is a cold start. The arm with kit pays for reading `kit skill COMMAND` each time,
  which is why it loses on the Gitea read and the server start, where `tea` and `curl` do the job
  in one call. A long session reads a sheet once.
- Contexts here are about 40,000 tokens. In a session at 300,000 every saved turn costs several
  times more; this run does not measure that.
- Gitea writes (opening and merging pull requests, task worktrees), ssh and deploys are not
  covered: they need a server to change.
- With two runs per cell, a difference under about 20% on one task is within the noise.
