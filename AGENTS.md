# gray-subagents — agent-facing usage

Spawn subagents with the `subagent_spawn` tool — it renders as a Subagent
card and returns a handle immediately. Runs are detached, named, and
steerable; they outlive this session and show up in the Agents panel. The
CLI below is the fallback for settings, inspection and steered follow-ups.

```
gray subagents run --name NAME [--model PROVIDER/MODEL]
    [--effort LEVEL] [--context CTX] [--tools CAPS] [--approve CAPS]
    [--isolation worktree] [--cwd REPO] [--host HOST] [--max-phases N] 'task'
gray subagents status [ID]
gray subagents view [ID] [--lines N]
gray subagents steer ID [--attach PATH]... 'follow-up'
gray subagents set ID [--model PROVIDER/MODEL] [--effort LEVEL]
gray subagents stop ID
gray subagents places [add|remove|default|check|up|down] ...
gray subagents settings [--model PROVIDER/MODEL] [--effort LEVEL]
    [--context CTX] [--max-running N]
```

- Always pass a descriptive `--name` — it labels the run in the Agents view.
- Per-run `--model`/`--effort`/`--context` override the global setting from
  `gray subagents settings` (`context` becomes the child's GRAY_COMPACT_AT; above 200k a
  Claude model uses its `[1m]` route — Haiku bills 5x past 100k).
- `--model` takes `PLUGIN:AUTH/MODEL`, e.g.
  `claude-sub:claude-login/claude-opus-5-5`, or any connected provider's id or
  name, e.g. `neon/gpt-6-3-astra`. A provider that is not connected is refused.
- `--tools` narrows the child's grant via gray-narrow — a child can never
  exceed its parent's set.
- ID accepts a name, unique hex prefix, a menu number from
  `gray subagents status`, or `last`. `steer` on a finished run resumes its
  own session.
- Raw `gray -p` fan-outs set GRAY_AGENT_NAME to carry a display name;
  `view`/`stop` also accept worker names and session slugs.
- `--isolation worktree` gives the child its own git worktree — required when
  parallel runs edit the same repo. The worktree is cut from `cwd`, which
  also sets a child's plain working directory (`subagent_spawn` takes `cwd`
  once, or per item in `tasks`); both default to this session's cwd. A
  worktree over a non-repo base fails before the run starts instead of
  running in place.
- `--host HOST` (a place name, ssh alias or user@host; `host` on `subagent_spawn`, once or
  per item in `tasks`) runs the whole child on another computer with the
  Gray, sign-ins and models there. `cwd` is then a folder there (default: its
  home); isolation and attachments do not apply. A model that is not
  available there fails and lists what is.
- `gray subagents places` lists named computers. A default place takes every
  run that names no `host`, no `cwd` that exists here and no isolation; `host`
  `local` is this computer. A place with an `up` command is a machine the user
  pays for: a run sent there starts it, and only `places down NAME` stops it.
- No time cap unless `timeout` (seconds) is passed to the subagent tool or
  GRAY_SUBAGENTS_TIMEOUT_SECS is set; a timed-out run reports partial output
  and stays steerable.
- A subagent can start its own with `subagent_spawn`, up to three levels deep
  and 24 live runs per chat. Its run stays open until they finish, and their
  reports arrive in it as messages. Stopping a run stops the ones it started.
  A run on another computer cannot start subagents.
- Subagents of one chat work as a team: each sees the others' names and tasks
  and messages any of them with `subagent_message`; `parent` reaches whoever
  started it. The message arrives headed `↳ from NAME`.
- `set` changes a run's model or effort from its next turn.
- `steer` (and `subagent_message`) on a running run writes the message into
  the live child's stdin: it lands at the child's next model step, not at
  turn end. Only a message no turn consumed is run as its own phase.
- A run is marked stalled after 2 consecutive phases with no successful tool
  call or the same error 3 times in a row; each run's phase budget (default
  32, GRAY_SUBAGENTS_MAX_PHASES) bounds steered follow-ups, and every
  transition is audited to `runs/<id>.events.jsonl`.
- The `subagent_spawn`/`subagent_check`/`subagent_message`/`subagent_stop`/
  `subagent_note` tools expose the same supervisor programmatically (handles +
  typed snapshots; no spawn budget, `max_running` caps concurrency). Do not
  invent other subagent tools.
