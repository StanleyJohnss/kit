# kit sessions — cost: where the limits went

`kit sessions cost` sums the token usage the transcripts record per request to the model; the
scope, the `--since` window, `--host` and the last line work as in [sessions.md](sessions.md).
Box's `claude-usage` prices Claude Code's chats in dollars per project and period for the
launcher, from its own hourly totals; this view reads the turns themselves, Codex's and
OpenCode's too, and splits them by what the agents did.

```
$ kit sessions cost --all --since 2026-10-31 --limit 2
Claude Code: 81,183 turns, 2,914 agents, 1,081M units
project                    turns   input write5m write1h    read  output   units context
acme-dashboard            41,041     79K    110M   10.8M  4,010M   29.9M    515M   417K
toolkit                   15,035     30K   47.3M    3.9M  1,457M   12.8M    194M   417K
5 more: raise --limit
main sessions: 7,949 turns in 64 sessions, 179M units (17%)
subagents: 73,234 turns in 2,850 agents, 902M units (83%)
largest context: <100K 2,067 agents 250M (23%); 100-200K 677 agents 424M (39%); 200-400K 154 agents 299M (28%); >400K 16 agents 107M (10%)
tool calls per turn: 0 1,662 turns 35.7M (3%); 1 73,579 turns 952M (88%); 2+ 5,942 turns 93.4M (9%)
cold cache: 423 turns after their file's first read most of their context past the cache: 33.2M tokens, 52.6M units (5%); pause before median 8.4m, p90 16.3m
top sessions:
  fc27a39e acme-dashboard 137M units, 10,010 turns: agents.md repo state sync
  59ef0a48 arcade 116M units, 8,634 turns: repo state verification
top agents:
  05362751 acme-dashboard 21.4M units, 588 turns: rust tools backend rewrite
  9ded5a63/agent-a6a33dd5 arcade 6.4M units, 284 turns: general-purpose: Promo site and signup form
~ priced as the nearest family: <synthetic> as claude-opus-5-5 (108 turns)
Codex: 1,693 turns, 166 agents, 15.6M units
…
since 2026-10-31, 3279 files read, all projects
```

**`sessions cost [--since 14d] [--project NAME | --all] [--by project|session|agent|model|day] [--limit 10] [--host ALIAS]`**
prints one section per tool, Claude Code, Codex and OpenCode, as their limits differ and their
units do not add up; a tool without turns in the window has none.

- A turn is one request to the model. A Claude Code message takes several transcript lines,
  one per content block, each with the same `message.usage`: it counts once, by `message.id`
  (else `requestId`, else its session, model and input counts, which its lines share and the
  growing context makes differ between requests), with the largest of each count. A Codex turn is an `event_msg` of type
  `token_count` whose `total_token_usage.total_tokens` grew, with its `last_token_usage`. An
  OpenCode turn is an assistant message with `tokens`. A turn copied into several files (a
  resumed session, a forked Codex session) counts once, in the file with the most turns. A
  turn older than `--since` is left out.
- The section's first line counts its turns, its agents (each transcript: a session's own
  file, a Claude subagent's, a Codex or OpenCode session) and its units. The table has one row
  per `--by` key, the most units first (days in order): `project` (default), `session` (a
  session with its subagents, with its title), `agent` (one transcript, `session/agent-<id>` as
  `grep` prints it, with its title), `model` or `day` (UTC). Its columns: the key, as wide as
  the longest up to 48 characters; turns; input read past the cache; cache writes for 5 minutes
  and for an hour; cache reads; output; units; the largest context of a turn, its whole input.
  Past `--limit` rows the rest are counted; by day the newest days stay.
- The summary splits the units into main sessions and subagents (a Claude file under
  `subagents/`, a Codex session whose `thread_source` is not `user`, which joins the session its
  `source.subagent.thread_spawn.parent_thread_id` names, an OpenCode child session),
  the agents by the largest context of their turns (under 100K, 100–200K, 200–400K, more), and
  the turns by their tool calls (0, 1, 2 or more `tool_use` blocks, Codex calls since the turn
  before, OpenCode `tool` parts).
- Cold cache: the turns after the first of their file that read less than half of their
  context from the cache, as a cache that expired is written again, with those tokens (Claude's
  cache writes; Codex's input past the cache, as Codex reports no writes), their units and the
  pause since the turn before them, median and 90th percentile.
- Then the top sessions and agents by units, `--limit` of each, with their project and title:
  Claude's latest `custom-title`, else its `ai-title`, a subagent's `agentType: description`
  from its `.meta.json`, else the first prompt that is no `isMeta` line or compaction summary;
  a Codex session's first prompt that is no injected instruction; an OpenCode session's title.
  A Codex id keeps 13 characters, as its first 8 are its start time to about a minute; a Codex
  subagent's place is `session/agent`.
- `--json` prints `sections`, each with `tool`, the totals (`turns`, `input`, `write_5m`,
  `write_1h`, `read`, `output`, `units`, `max_context`), `agents`, `rows` and `rest`, `main` and
  `subagents`, `context` and `calls` (each part with `name`, `agents` where it counts agents, and
  the totals), `cold` (with `uncached`, `pause_median_ms`, `pause_p90_ms`), `top_sessions` and
  `top_agents` (with the full `session` and `agent` ids, `project` and `title`) and
  `estimated`; then `since`, `project`, `seen` and `read`.

## Units

A unit is the price of one Opus 5.5 input token, $4 per million: a turn's units are its tokens
of each kind at its model's price, over $4 per million. That makes the kinds of tokens weigh
input ×1, a 5-minute cache write ×1.25, a 1-hour write ×2, a cache read ×0.1 (×0.05 on Opus 5.5
and Sonnet 5.5, ×0.025 on Fable 5.2 and 5.1) and output ×5, times the model's weight against
Opus 5.5 (Fable 5.2 ×2, Sonnet 5.5 ×0.5, Haiku 5.5 ×0.025). Fast mode doubles a turn (Claude's
`usage.speed` `fast`), and a Haiku 5.5 turn of more than 100K of context counts five times.

Anthropic's public prices of 2026-11-14 (platform.claude.com/docs/en/about-claude/pricing), in
dollars per million tokens of input, 5-minute write, 1-hour write, cache read and output:

| Model id | Input | 5m write | 1h write | Read | Output |
| --- | --- | --- | --- | --- | --- |
| `claude-fable-5-2`, `claude-mythos-5-2` | 8 | 10 | 16 | 0.20 | 40 |
| `claude-fable-5-1`, `claude-mythos-5-1` | 10 | 12.50 | 20 | 0.25 | 50 |
| `claude-fable-5`, `claude-mythos-5` | 10 | 12.50 | 20 | 1 | 50 |
| `claude-opus-5-5` | 4 | 5 | 8 | 0.20 | 20 |
| `claude-opus-5`, `claude-opus-4-5` to `claude-opus-4-8` | 5 | 6.25 | 10 | 0.50 | 25 |
| `claude-opus-4`, `claude-opus-4-1` | 15 | 18.75 | 30 | 1.50 | 75 |
| `claude-sonnet-5-5` | 2 | 2.50 | 4 | 0.10 | 10 |
| `claude-sonnet-5` | 2 | 2.50 | 4 | 0.20 | 10 |
| `claude-sonnet-4` to `claude-sonnet-4-6` | 3 | 3.75 | 6 | 0.30 | 15 |
| `claude-haiku-5-5` | 0.10 | 0.125 | 0.20 | 0.01 | 0.50 |
| `claude-haiku-4-5` | 1 | 1.25 | 2 | 0.10 | 5 |

A model id takes the longest id of the table it starts with, followed by anything but a
digit (`claude-opus-4-20250514` is Opus 4, `claude-opus-4-6[1m]` Opus 4.6). Another id takes
the current model of the family its name holds (`fable` and `mythos` Fable 5.2, `opus` Opus 5.5,
`sonnet` Sonnet 5.5, `haiku` Haiku 5.5), else Opus 5.5: Claude's `<synthetic>` messages, which
carry no tokens, and Codex's and OpenCode's models, whose units are thus Opus 5.5 prices of
their tokens and compare only within their section. The line `~ priced as the nearest family`
names those ids with the price they took and their turns; `--json` has them in `estimated`.

## Reading

The sources are those of `grep`, every file modified within `--since` read whole on every core,
largest first. Claude lines that start with `{"type":"` and are no `user`, `assistant`,
`ai-title` or `custom-title` line are skipped unparsed. The fields read, as of November 2026:

- Claude: an assistant line's `message.id`, `message.model`, `timestamp`, `cwd` (the project)
  and `message.usage`: `input_tokens`, `cache_creation_input_tokens`, of which
  `cache_creation.ephemeral_1h_input_tokens` are 1-hour writes and the rest 5-minute ones,
  `cache_read_input_tokens`, `output_tokens` and `speed`; its `tool_use` blocks are its calls
  (a Bash call's `input.command` its command line), and a user line's `tool_result` gives a
  call's output size.
- Codex: `turn_context`'s `model` and `cwd`; `token_count`'s `last_token_usage`, whose
  `input_tokens` hold `cached_input_tokens` (reads) and `cache_write_input_tokens` (writes,
  counted as 5-minute ones), and `output_tokens`, reasoning included; `function_call` and
  `custom_tool_call` items are the calls of the turn that follows them; the shell calls are
  `exec_command`, its `arguments.cmd`, and the `cmd` literals of an `exec` call.
- OpenCode: an assistant message's `modelID`, `tokens.input`, `tokens.cache.write`,
  `tokens.cache.read`, `tokens.output` and `tokens.reasoning` (added to output), and its `tool`
  parts, a `shell` part's `state.input.command` its command line.

On box (8 cores, 11 GB of Claude transcripts, 212 MB of Codex), `--all --since 14d` takes 3.5 s
with the files in the page cache and 9 s without, and 125 MB of memory, in a debug build.

## Chains

`kit sessions chains [--since 14d] [--project NAME | --all] [--agents all|main|sub]
[--match REGEX] [--limit N] [--host ALIAS]` reads the same turns and ranks the pairs and triples
of consecutive turns of one agent's file that each issued exactly one tool call: the candidates
for one command. A step is the call's tool (`Read`, `Edit`, `Agent`), or for a shell call the
program and subcommand of its main command, the first simple command with a program that no
pipe feeds (`cd dir && grep x f | head` is `grep`), named by the rule of `cmds` over the same
commands: `git show` when two thirds of the program's commands in all the shell calls of the
scope and `--since` have a subcommand, whatever `--agents` takes, else `git`. A Codex `exec` call
with several commands is its first. A shell call with only `cd`, or an `exec` call whose
commands kit cannot read, is its tool: `Bash`, `exec`. Pairs and triples are overlapping windows, so three `sed` turns in a
row are two `sed → sed` pairs and one triple. A turn with no call or several, one outside the
scope or `--since`, or a copy a resumed file holds of a turn counted elsewhere ends a chain.

```
$ kit sessions chains --all --agents sub --limit 2
subagents: 72,260 turns in 2,848 agents, 882M units; 66,932 turns (92%) with one call
         units   count  pairs
         75.8M   3,529  grep → sed
                        kit sessions show 790fbb6b/agent-a679e277 --entry 53
                        kit sessions show 790fbb6b/agent-af5ca458 --entry 34
         69.4M   2,818  grep → grep
                        kit sessions show 9ded5a63/agent-ababa1d2 --entry 439
                        kit sessions show b092f40a/agent-a3406bcd --entry 260
         units   count  triples
         43.9M   1,271  grep → sed → grep
                        kit sessions show b092f40a/agent-ad828356 --entry 133
                        kit sessions show fc27a39e/agent-abcb8cae --entry 57
         36.3M   1,040  git show → git show → git show
                        kit sessions show aeb93afd/agent-a27fa614 --entry 8
                        kit sessions show aeb93afd/agent-a6cfa513 --entry 14
4,371 more pairs, 15,113 more triples: raise --limit
since 14d, 3279 files read, all projects
```

A chain's units are the sum of its turns' units, each turn's units counted in every window it
is part of; rows rank by units, then count. The first line counts the turns and agents
`--agents` takes; a turn copied into several files counts once among all the agents, in the
file `cost` counts it in, before `--agents` picks, so the main sessions' and the subagents'
turns add up to all. An empty triples section is left out. Each row prints the two dearest instances of different agents as the command
that opens the chain's first call: a Claude subagent as `SESSION/agent-ID`, a Codex or
OpenCode subagent by its own id. `--match` keeps the chains with a step the regular expression
finds, in a shell step's main command as `cmds --match` reads it (the raw words, then the words
from the program's on) or in another step's tool name: `--match 'git show \S+:'` keeps the
chains around a `git show REV:FILE`. `--limit` (15) applies to the pairs and to the triples.
`--json` prints `pairs` and `triples` (`steps`, `count`, `units`, `examples` with `session`,
`agent`, `entry`, `units` and `show`), `rest_pairs`, `rest_triples`, `turns`, `single` (those
with one call), `agents`, `units` and `of`. On box `--all --since 14d` takes 4.9 s and 175 MB
in a debug build.
