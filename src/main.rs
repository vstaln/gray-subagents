use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use gray_subagents::widget::{
    AgentRow, AgentState, pretty_model, quota_note, render_menu, render_widget_spans, state_icon,
};
use serde_json::{Value, json};

#[allow(dead_code)]
#[path = "mods/advisor.rs"]
mod advisor;
#[path = "mods/agents.rs"]
mod agents;
mod model_catalog;
#[path = "mods/narrow.rs"]
mod narrow;
#[path = "mods/narrow_lib.rs"]
pub mod narrow_lib;
mod panel;
mod parts;
mod runs;
use std::{
    io::{self, BufRead, Write},
    path::PathBuf,
    process::{Command, Stdio},
};

#[derive(Parser)]
#[command(
    name = "gray-subagents",
    version,
    about = "Gray subagent plugin: Bash commands and an on-demand agents panel",
    after_help = USAGE_DETAIL
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Action>,
}
#[derive(Subcommand)]
enum Action {
    #[command(about = "Show or change the default model, effort, context and concurrency")]
    Settings {
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// Context ceiling for children, exported as GRAY_COMPACT_AT
        /// ("90k", "300k", "1m", or "auto").
        #[arg(long)]
        context: Option<String>,
        #[arg(long)]
        max_running: Option<u32>,
    },
    #[command(about = "Start a named subagent run")]
    Run {
        #[arg(required = true, num_args = 1..)]
        task: Vec<String>,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
        /// Context ceiling for this child (GRAY_COMPACT_AT): "90k", "300k",
        /// "1m", or "auto". Above 200k a Claude model takes its [1m] route.
        #[arg(long)]
        context: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// Capability allowlist for the child (gray-narrow), e.g.
        /// "read,grep,bash:*". Requires gray-narrow installed; the grant can
        /// only ever shrink a parent's own GRAY_NARROW_GRANT.
        #[arg(long)]
        tools: Option<String>,
        /// Approve gated capabilities for this run (e.g. "tool:bash").
        #[arg(long)]
        approve: Option<String>,
        /// Run the child in its own git worktree — use it when parallel
        /// runs edit the same repository so they cannot collide.
        #[arg(long)]
        isolation: Option<String>,
        /// Working directory for the child, and the repo a worktree is cut
        /// from with --isolation. Defaults to this session's cwd.
        #[arg(long)]
        cwd: Option<String>,
        /// Run the whole child on another computer over ssh: a place from
        /// `gray subagents places`, an ssh alias or user@host, or 'local'. It uses the Gray and sign-ins there, and --cwd is a
        /// folder there (default: the home folder).
        #[arg(long)]
        host: Option<String>,
        /// Phase budget for this run — the task turn plus each steered
        /// follow-up (1-1024, default 32; GRAY_SUBAGENTS_MAX_PHASES overrides).
        #[arg(long)]
        max_phases: Option<u32>,
    },
    #[command(about = "Send a follow-up to a run; a finished run resumes its session")]
    Steer {
        run_id: String,
        #[arg(required_unless_present = "attach", num_args = 1..)]
        message: Vec<String>,
        #[arg(long, value_name = "PATH", help = "Attach a file (repeatable)")]
        attach: Vec<PathBuf>,
    },
    #[command(about = "Change a run's model or effort from its next turn")]
    Set {
        run_id: String,
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<String>,
    },
    /// Name the computers runs can be sent to with --host: list, add, remove,
    /// default, check, up and down.
    #[command(disable_help_flag = true)]
    Places {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    #[command(hide = true)]
    Entries {
        /// Include runs from every session, not just this one.
        #[arg(long)]
        all: bool,
        /// Leave out runs that have finished.
        #[arg(long)]
        running: bool,
    },
    #[command(hide = true)]
    Menu,
    #[command(hide = true)]
    Open { target: String },
    #[command(about = "List this session's runs, or show one")]
    Status {
        run_id: Option<String>,
        /// Show every run across all sessions, not just this session's.
        #[arg(long)]
        all: bool,
    },
    /// Print a run or worker's transcript tail (task + tool calls + replies).
    View {
        /// Bare `view` shows the most recent run.
        target: Option<String>,
        #[arg(long, default_value = "40")]
        lines: usize,
    },
    /// Cancel a run by name/id, or bare / `all` for this session's runs.
    /// `--global` stops every running run on this machine, other sessions included.
    Stop {
        run_id: Option<String>,
        /// Stop runs owned by every session, not just this one.
        #[arg(long)]
        global: bool,
    },
    #[command(hide = true)]
    Widget {
        #[arg(long)]
        demo: bool,
        /// Skip the first N agent rows when rendering the band (paging).
        #[arg(long, default_value_t = 0)]
        offset: usize,
    },
    #[command(hide = true)]
    Manifest,
}
pub(crate) fn home() -> Result<PathBuf> {
    std::env::var_os("GRAY_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".gray")))
        .context("cannot resolve Gray home")
}
pub(crate) fn write_atomic(path: &std::path::Path, bytes: &[u8]) -> Result<()> {
    if std::fs::read(path).is_ok_and(|old| old == bytes) {
        return Ok(());
    }
    let dir = path.parent().context("path has no parent")?;
    std::fs::create_dir_all(dir)?;
    let mut file = tempfile::NamedTempFile::new_in(dir)?;
    file.write_all(bytes)?;
    let mut attempt = 0;
    loop {
        match file.persist(path) {
            Ok(_) => return Ok(()),
            Err(_) if std::fs::read(path).is_ok_and(|old| old == bytes) => return Ok(()),
            Err(e) => {
                attempt += 1;
                if attempt >= 20 {
                    return Err(e.error.into());
                }
                file = e.file;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
        }
    }
}
pub(crate) fn settings(
    model: Option<String>,
    cap: Option<u32>,
    effort: Option<String>,
    context: Option<String>,
) -> Result<Value> {
    let path = home()?.join("subagents/settings.json");
    let mut value: Value = match std::fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => json!({"max_running":128,"model":null}),
        Err(e) => return Err(e.into()),
    };
    anyhow::ensure!(value.is_object(), "settings must be an object");
    let changed = model.is_some() || cap.is_some() || effort.is_some() || context.is_some();
    // "none"/"inherit"/"default" clear a field back to unset (inherit).
    let clears = |v: &str| {
        matches!(
            v.trim().to_lowercase().as_str(),
            "" | "none" | "null" | "inherit" | "default"
        )
    };
    if let Some(model) = model {
        value["model"] = if clears(&model) {
            Value::Null
        } else {
            json!(resolve_model(&model)?)
        };
    }
    if let Some(effort) = effort {
        value["effort"] = if clears(&effort) {
            Value::Null
        } else {
            json!(check_effort(&effort)?)
        };
    }
    if let Some(context) = context {
        value["context"] = if clears(&context) {
            Value::Null
        } else {
            json!(check_context(&context)?)
        };
    }
    if let Some(cap) = cap {
        anyhow::ensure!((1..=1024).contains(&cap), "max-running must be 1–1024");
        value["max_running"] = json!(cap);
    }
    if changed {
        let bytes = format!("{}\n", serde_json::to_string_pretty(&value)?);
        write_atomic(&path, bytes.as_bytes())?;
    }
    Ok(value)
}
#[cfg(target_os = "linux")]
fn context_runs(args: &Value) -> Result<Option<Vec<String>>> {
    #[derive(serde::Serialize, serde::Deserialize)]
    struct Index {
        modified: std::time::SystemTime,
        active: bool,
        sessions: std::collections::BTreeSet<String>,
    }
    let Some(sid) = owner_session(args["session"]["id"].as_str()) else {
        return Ok(None);
    };
    let root = home()?.join("subagents");
    let dir = root.join("runs");
    let lock = std::fs::File::open(dir.join(".lock"))?;
    lock.lock_shared()?;
    let modified = dir.metadata()?.modified()?;
    let path = root.join("context-index-v1.json");
    let known = std::fs::read(&path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Index>(&bytes).ok())
        .filter(|index| index.modified == modified);
    if known
        .as_ref()
        .is_some_and(|index| !index.active && !index.sessions.contains(&sid))
    {
        return Ok(Some(Vec::new()));
    }
    let mut index = Index {
        modified,
        active: false,
        sessions: Default::default(),
    };
    let now = now_epoch();
    let mut runs = Vec::new();
    let (mut mine, mut queued, mut orphaned) = (false, false, false);
    for job in runs::rows(&dir)? {
        let status = job["status"].as_str().unwrap_or("lost");
        let owner = job["session_id"].as_str().unwrap_or("");
        let active = matches!(status, "running" | "waiting" | "stopping");
        let live = active || status == "queued";
        index.active |= live;
        queued |= status == "queued";
        orphaned |= active
            && job["supervisor_birth"].as_str().is_some_and(|birth| {
                let pid = job["supervisor_pid"].as_u64().unwrap_or(0);
                start_ticks(pid).map(|t| t.to_string()).as_deref() != Some(birth)
            });
        let told = !live
            && job["noticed"] == true
            && (job["name"].is_null()
                || job["finished"]
                    .as_f64()
                    .is_some_and(|t| t != 0.0 && now - t > 86400.0));
        if !live && !told {
            index.sessions.insert(owner.to_string());
        }
        let wanted = !told && owner == sid;
        mine |= wanted;
        if (live || wanted)
            && let Some(rid) = job["run_id"].as_str()
        {
            runs.push(rid.to_string());
        }
    }
    if known.is_none() {
        write_atomic(&path, &serde_json::to_vec(&index)?)?;
    }
    if queued {
        return Ok(None);
    }
    if !mine && !orphaned {
        runs.clear();
    }
    Ok(Some(runs))
}
// Retain the tested Python process supervisor while the UI/CLI is native Rust.
// Embedded source makes the installed executable independent of the source tree.
fn runtime() -> Result<PathBuf> {
    let dir = home()?.join("subagents/runtime");
    std::fs::create_dir_all(&dir)?;
    let embedded: &[u8] = include_bytes!("../mod");
    let mut digest: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in embedded {
        digest ^= u64::from(*byte);
        digest = digest.wrapping_mul(0x0000_0100_0000_01b3);
    }
    let runtime = dir.join(format!("supervisor-{digest:016x}.py"));
    if !runtime.exists() {
        write_atomic(&runtime, embedded)?;
    }
    Ok(runtime)
}
pub(crate) fn backend(
    action: &str,
    #[allow(unused_mut)] mut args: Value,
    model: Option<&str>,
    effort: Option<&str>,
) -> Result<Value> {
    #[cfg(target_os = "linux")]
    if matches!(action, "context" | "notices")
        && std::env::var_os("GRAY_SUBAGENTS_ACTIVE").is_none()
        && let Ok(Some(runs)) = context_runs(&args)
    {
        if runs.is_empty() {
            return Ok(json!({"text":""}));
        }
        args["runs"] = json!(runs);
    }
    let cfg = settings(None, None, None, None)?;
    let script = concat!(
        "import sys,json\nns={'__name__':'gray_subagents_backend','__file__':sys.argv[1]}\nexec(compile(open(sys.argv[1],encoding='utf-8').read(),sys.argv[1],'exec'),ns)\nargs=json.load(sys.stdin)\naction=sys.argv[2]\n",
        "if action=='run': result=ns['spawn_jobs'](args,args.get('session') or {'cwd':__import__('os').getcwd()})\n",
        "elif action=='status': result=ns['status_job'](args.get('run_id'),(args.get('session') or {}).get('id',''),bool(args.get('all')))\n",
        "elif action=='view': result=ns['view_transcript'](args.get('run_id'),args.get('lines'),args.get('fetch',True))\n",
        "elif action=='stop': result=ns['stop_job'](args.get('run_id'),(args.get('session') or {}).get('id',''),bool(args.get('global')))\n",
        "elif action=='steer': result=ns['steer_job'](args['run_id'],args['message'],(args.get('session') or {}).get('id',''),bool(args.get('files')))\n",
        "elif action=='set': result=ns['set_run'](args['run_id'],args.get('model'),args.get('effort'),(args.get('session') or {}).get('id',''))\n",
        "elif action=='adopt': result=ns['adopt_runs'](args['source'],args['session']['id'],args.get('before_ms'))\n",
        "elif action=='context': result={'text':ns['completion_notices'](args.get('cwd'),(args.get('session') or {}).get('id',''),True,args.get('runs'))}\n",
        "elif action=='notices': result={'text':ns['completion_notices'](args.get('cwd'),(args.get('session') or {}).get('id',''),False,args.get('runs'))}\n",
        "print(json.dumps(result))\n"
    );
    // ValueError is the supervisor's user-facing refusal ("unknown run",
    // "name reserved"): surface its message, not a Python traceback.
    let script = format!(
        "try:\n{}\nexcept ValueError as e:\n    sys.stderr.write(str(e)+'\\n'); sys.exit(1)\n",
        script
            .lines()
            .map(|l| format!("    {l}"))
            .collect::<Vec<_>>()
            .join("\n")
    );
    let runtime = runtime()?;
    let mut cmd = Command::new(python_program());
    // gray-narrow is folded into this binary: default GRAY_NARROW_BIN to
    // ourselves so `run --tools` works without a separate install.
    if std::env::var_os("GRAY_NARROW_BIN").is_none()
        && let Ok(me) = std::env::current_exe()
    {
        cmd.env("GRAY_NARROW_BIN", me);
    }
    cmd.arg("-c").arg(&script).arg(&runtime).arg(action);
    if let Some(m) = args["session"]["model"].as_object() {
        if let Some(id) = m
            .get("id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            cmd.env("GRAY_MODEL", id);
        }
        let pid = m
            .get("provider_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        if pid != std::env::var("GRAY_PROVIDER_ID").ok().as_deref() {
            cmd.env_remove("GRAY_AUTH_REF")
                .env_remove("GRAY_BASE_URL")
                .env_remove("GRAY_CREDENTIAL_SOURCE");
            match pid {
                Some(p) => {
                    cmd.env_remove("GRAY_API_KEY");
                    cmd.envs(crate::model_catalog::provider_identity_env(p, &home()?));
                }
                None => {
                    cmd.env_remove("GRAY_PROVIDER_ID");
                }
            }
            if pid.is_none()
                && let Some(b) = m
                    .get("base_url")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            {
                cmd.env("GRAY_BASE_URL", b)
                    .env("GRAY_PROVIDER_ID", "")
                    .env("GRAY_AUTH_REF", "")
                    .env("GRAY_CREDENTIAL_SOURCE", "");
            }
        }
    }
    if let Some(cap) = cfg["max_running"].as_u64() {
        cmd.env("GRAY_SUBAGENTS_MAX_RUNNING", cap.to_string());
    }
    if let Some(model) = model.or(cfg["model"].as_str()) {
        cmd.env("GRAY_MODEL", model)
            .env("GRAY_SUBAGENTS_MODEL_CHOSEN", "1");
    } else {
        cmd.env_remove("GRAY_SUBAGENTS_MODEL_CHOSEN");
    }
    if let Some(effort) = effort.or(cfg["effort"].as_str()) {
        cmd.env("GRAY_THINKING_EFFORT", effort);
    }
    if let Some(context) = cfg["context"].as_str() {
        cmd.env("GRAY_COMPACT_AT", context);
    }
    // GRAY_SUBAGENTS_BIN is the explicit override; GRAY_BIN only fills it in
    // when unset, so a caller's chosen binary is never clobbered.
    if std::env::var_os("GRAY_SUBAGENTS_BIN").is_none()
        && let Some(bin) = std::env::var_os("GRAY_BIN")
    {
        cmd.env("GRAY_SUBAGENTS_BIN", bin);
    }
    // Owning-session marker for the whole tree under this call: the
    // supervisor's children inherit os.environ, so GRAY_SESSION_ID here
    // scopes grandchildren to the caller's session without /proc sniffs.
    if let Some(sid) = args["session"]["id"].as_str().filter(|s| !s.is_empty()) {
        cmd.env("GRAY_SESSION_ID", sid);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Python 3 is required for the process supervisor")?;
    child
        .stdin
        .take()
        .context("Python 3 stdin was not piped")?
        .write_all(args.to_string().as_bytes())?;
    let out = child.wait_with_output()?;
    anyhow::ensure!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(serde_json::from_slice(&out.stdout)?)
}
/// Parts of this plugin that can be switched on and off. Subagents themselves
/// are not one: the plugin is that.
const PARTS: &[parts::Part] = &[parts::Part {
    name: "advisor",
    default: false,
    description: "/advise: ask a second model what it thinks before you go on",
}];

fn parts() -> parts::Parts {
    parts::Parts::load("subagents", PARTS)
}

fn manifest(parts: &parts::Parts) -> Value {
    let mut m = json!({"name":"subagents","version":env!("CARGO_PKG_VERSION"),"protocol":"1.1","widget":true,"tools":[],"capabilities":["widget.override","host.say"],"completion":[{"arg":"run","description":"start a named subagent run"},{"arg":"status","description":"list this session's runs, or show one"},{"arg":"view","description":"transcript tail of a run"},{"arg":"steer","description":"message a run; resumes a finished one"},{"arg":"set","description":"change a run's model or effort"},{"arg":"stop","description":"cancel a run, or all of this session's"},{"arg":"places","description":"computers runs can be sent to"},{"arg":"settings","description":"default model, effort, context, concurrency"}],"commands":["/subagents"],"command_descriptions":{"/subagents":"launch and manage subagents"},"hooks":["prompt/context","tool/before"],"subcommands":["subagents"],"turn_local":{"/subagents":["","status","view"]}});
    // Folded-in surfaces ride this manifest too: gray-narrow's tools
    // (narrow_delegate) plus the subagent_* model-facing tools.
    let mut tools: Vec<Value> = narrow::manifest_narrow()
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    tools.extend(
        agents::manifest_tools()
            .as_array()
            .cloned()
            .unwrap_or_default(),
    );
    m["tools"] = json!(tools);
    m["parts"] = parts.manifest(PARTS);
    if parts.on("advisor") {
        let part = advisor::manifest();
        if let Some(commands) = m["commands"].as_array_mut() {
            commands.push(json!("/advise"));
        }
        m["command_descriptions"]["/advise"] = part["command_descriptions"]["/advise"].clone();
    }
    m
}
fn widget(demo: bool, offset: usize) -> Result<Value> {
    let mut rows = Vec::new();
    if demo {
        rows.push(AgentRow {
            name: "auth-survey".into(),
            description: "Find authentication entry points".into(),
            stats: "14.2s".into(),
            model: "Haiku 5.5".into(),
            result: String::new(),
            state: AgentState::Running {
                activity: "searching…".into(),
            },
        });
        rows.push(AgentRow {
            name: "session-check".into(),
            description: "Check session handling".into(),
            stats: "38.4s".into(),
            model: "Haiku 5.5".into(),
            result: String::new(),
            state: AgentState::Running {
                activity: "reading…".into(),
            },
        });
    } else {
        rows = collect_entries(false, false)?
            .into_iter()
            .map(|entry| entry.row)
            .collect();
    }
    let (text, ranges) = render_widget_spans(&rows, offset);
    // `shimmer_lines` stays for hosts that predate `shimmer_ranges`.
    let mut shimmer: Vec<usize> = ranges.iter().map(|r| r.0).collect();
    shimmer.dedup();
    Ok(json!({"version":1,"text":text,"shimmer_lines":shimmer,"shimmer_ranges":ranges}))
}

/// One selectable Agents-menu row: the widget's [`AgentRow`] display plus
/// the identity every verb resolves and the run's own gray session.
pub(crate) struct Entry {
    pub row: AgentRow,
    /// What `view`/`stop`/`steer`/`chat`/`open` accept: the run_id for
    /// managed runs; for adopted `gray -p` workers the session slug when
    /// known (foreign_session_id resolves it), else the worker name.
    pub target: String,
    /// The run's own gray session — a real resumable session, the same
    /// model as opencode's child sessions (`parent_id`) and Claude Code's
    /// job sessions. Empty while the child has not reached one, or for
    /// foreign workers holding no `.open` file.
    pub session: String,
    pub host: String,
    /// Registry status verbatim; adopted workers are always "running".
    pub status: String,
    pub owner: String,
    pub parent: String,
    pub model: String,
    pub provider: String,
    pub effort: String,
    /// Registry runs accept steer/chat; raw `gray -p` workers do not.
    pub managed: bool,
    /// Creation time — `last` selects the newest run regardless of the
    /// finished-first display grouping.
    pub created: f64,
}

fn quota_left(reset_at: Option<f64>, now: f64) -> String {
    let Some(reset_at) = reset_at else {
        return String::new();
    };
    let left = (reset_at - now).max(0.0) as u64;
    if left >= 3600 {
        format!("{}h {:02}m", left / 3600, left % 3600 / 60)
    } else {
        format!("{}m", left.div_ceil(60))
    }
}

pub(crate) fn collect_entries(include_stale: bool, all: bool) -> Result<Vec<Entry>> {
    let cwd = std::env::current_dir()?;
    let my_sid = owner_session(None);
    let dir = home()?.join("subagents/runs");
    let mut managed_pids = std::collections::HashSet::new();
    let mut entries = Vec::new();
    if dir.is_dir() {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_secs_f64();
        let mut jobs = runs::rows(&dir)?;
        jobs.sort_by(|a, b| {
            a["created"]
                .as_f64()
                .unwrap_or(0.0)
                .total_cmp(&b["created"].as_f64().unwrap_or(0.0))
                .then_with(|| a["run_id"].as_str().cmp(&b["run_id"].as_str()))
        });
        for job in jobs {
            let status = job["status"].as_str().unwrap_or("lost");
            let host = job["host"]
                .as_str()
                .filter(|h| !h.is_empty())
                .map(|h| job["place"].as_str().unwrap_or(h))
                .unwrap_or("");
            let active = matches!(status, "running" | "stopping" | "waiting");
            // A queued run holds no slot and has no `finished` stamp yet, so it
            // is live for the stale-row filter as well.
            let live = active || status == "queued";
            // Any run whose child is still alive is managed, whatever its status:
            // a stopped or finished run can leave its child running for a while,
            if let Some(pid) = job["child_pid"].as_u64()
                && match job["child_birth"].as_str() {
                    Some(birth) => {
                        start_ticks(pid).map(|t| t.to_string()).as_deref() == Some(birth)
                    }
                    None => true,
                }
            {
                managed_pids.insert(pid);
            }
            let job_sid = job["session_id"].as_str().unwrap_or("");
            let visible = if job_sid.is_empty() {
                my_sid.is_none() && job["cwd"].as_str().map(PathBuf::from).as_ref() == Some(&cwd)
            } else {
                my_sid.as_deref() == Some(job_sid)
                    || my_sid.is_some() && my_sid.as_deref() == job["team"].as_str()
            };
            if !all && !visible {
                continue;
            }
            // The widget fades finished runs quickly; the menu keeps them
            // selectable (that's where `open`/`chat` act on them).
            if !include_stale && !live && now - job["finished"].as_f64().unwrap_or(0.0) > 30.0 {
                continue;
            }
            let state = match status {
                "running" | "stopping" => AgentState::Running {
                    activity: if status == "stopping" {
                        "stopping…".into()
                    } else {
                        // The child's own transcript says `$ ls src`; the
                        // registry only knows the bare tool name. Rows
                        // show the command — the `$ ` prompt marker stays
                        // in the record, not the UI.
                        let a = job["child_session"]
                            .as_str()
                            .filter(|s| !s.is_empty() && host.is_empty())
                            .and_then(session_activity)
                            .unwrap_or_else(|| job["activity"].as_str().unwrap_or("").into());
                        let a = a.strip_prefix("$ ").unwrap_or(&a);
                        if a.is_empty() {
                            "working…".into()
                        } else {
                            a.into()
                        }
                    },
                },
                "waiting" => AgentState::WaitingQuota {
                    reset_in: quota_left(job["quota_reset"].as_f64(), now),
                },
                "queued" => AgentState::Queued,
                "completed" => AgentState::Completed,
                "stopped" => AgentState::Stopped,
                _ => AgentState::Failed {
                    error: job["error"].as_str().unwrap_or(status).into(),
                },
            };
            entries.push(Entry {
                row: AgentRow {
                    name: job["name"]
                        .as_str()
                        .or_else(|| job["run_id"].as_str().and_then(|r| r.get(..8)))
                        .unwrap_or("run")
                        .into(),
                    description: {
                        let t: String = job["task"]
                            .as_str()
                            .unwrap_or("")
                            .chars()
                            .take(160)
                            .collect();
                        if job["task"].as_str().unwrap_or("").chars().count() > 160 {
                            format!("{t}…")
                        } else {
                            t
                        }
                    },
                    stats: fmt_elapsed(
                        (job["finished"].as_f64().unwrap_or(now)
                            - job["created"].as_f64().unwrap_or(now))
                        .max(0.0),
                    ),
                    model: {
                        let mut m = pretty_model(job["model"].as_str().unwrap_or(""));
                        for part in [
                            job["effort"].as_str().unwrap_or("").to_string(),
                            job["context"]
                                .as_str()
                                .filter(|c| !c.is_empty())
                                .map(|c| format!("ctx {c}"))
                                .unwrap_or_default(),
                            Some(host)
                                .filter(|h| !h.is_empty())
                                .map(|h| format!("on {h}"))
                                .unwrap_or_default(),
                        ] {
                            if !part.is_empty() {
                                m.push_str(&format!(" · {part}"));
                            }
                        }
                        m
                    },
                    result: job["result"].as_str().unwrap_or("").into(),
                    state,
                },
                target: job["run_id"].as_str().unwrap_or("").into(),
                session: job["child_session"]
                    .as_str()
                    .filter(|_| host.is_empty())
                    .unwrap_or("")
                    .into(),
                host: host.into(),
                status: status.into(),
                owner: job["session_id"].as_str().unwrap_or("").into(),
                parent: job["parent_run"].as_str().unwrap_or("").into(),
                model: job["model"].as_str().unwrap_or("").into(),
                provider: job["provider_arg"].as_str().unwrap_or("").into(),
                effort: job["effort"].as_str().unwrap_or("").into(),
                managed: true,
                created: job["created"].as_f64().unwrap_or(0.0),
            });
        }
    }
    for w in foreign_scan(&managed_pids, !all) {
        entries.push(Entry {
            target: w.session.clone().unwrap_or_else(|| w.name.clone()),
            session: w.session.clone().unwrap_or_default(),
            host: String::new(),
            status: "running".into(),
            owner: String::new(),
            parent: String::new(),
            model: String::new(),
            provider: String::new(),
            effort: String::new(),
            managed: false,
            created: now_epoch() - w.elapsed,
            row: AgentRow {
                name: w.name,
                description: if w.task.is_empty() {
                    "gray -p".into()
                } else {
                    w.task.chars().take(160).collect()
                },
                model: pretty_model(&w.model),
                result: String::new(),
                stats: format!(
                    "{}{}",
                    fmt_elapsed(w.elapsed),
                    if w.cwd_base.is_empty() {
                        String::new()
                    } else {
                        format!(" · {}", w.cwd_base)
                    }
                ),
                state: AgentState::Running {
                    activity: w.activity,
                },
            },
        });
    }
    Ok(entries)
}

/// Display order for the menu and the Agents panel: live work first —
/// running/queued rows you check on — then finished ones; each group
/// newest-first. Menu numbers follow this order.
pub(crate) fn menu_order(mut entries: Vec<Entry>) -> Vec<Entry> {
    let live = |e: &Entry| {
        matches!(
            e.row.state,
            AgentState::Running { .. } | AgentState::WaitingQuota { .. } | AgentState::Queued
        )
    };
    entries.sort_by(|a, b| {
        live(b)
            .cmp(&live(a))
            .then(b.created.total_cmp(&a.created))
            .then(b.target.cmp(&a.target))
    });
    entries
}

/// `N` (a menu number), exact name, session slug, run-id prefix, or `last`
/// → the entry. Names win over numbers so a run literally called `2`
/// stays addressable.
pub(crate) fn resolve_entry<'a>(entries: &'a [Entry], target: &str) -> Option<&'a Entry> {
    entries
        .iter()
        .find(|e| e.row.name == target)
        .or_else(|| {
            target
                .parse::<usize>()
                .ok()
                .and_then(|n| n.checked_sub(1))
                .and_then(|i| entries.get(i))
        })
        .or_else(|| {
            entries
                .iter()
                .find(|e| !e.session.is_empty() && e.session == target)
        })
        .or_else(|| {
            entries
                .iter()
                .find(|e| target.len() >= 4 && !e.target.is_empty() && e.target.starts_with(target))
        })
        .or_else(|| {
            (target == "last")
                .then_some(
                    entries
                        .iter()
                        .max_by(|a, b| a.created.total_cmp(&b.created)),
                )
                .flatten()
        })
}

/// A menu number resolves against this session's rows; anything else
/// passes through for the backend's own name/prefix/`last` resolution.
/// (`all`/`mine`/names parse as non-numeric and pass untouched.)
pub(crate) fn menu_target(target: &str) -> String {
    if target.parse::<usize>().is_err() {
        return target.to_string();
    }
    let Ok(entries) = collect_entries(true, false) else {
        return target.to_string();
    };
    let entries = menu_order(entries);
    resolve_entry(&entries, target)
        .map(|e| e.target.clone())
        .unwrap_or_else(|| target.to_string())
}

/// The interactive `/subagents` menu: same flat voice as the widget, each
/// row numbered so one word selects it. Session-scoped like the widget.
pub(crate) fn menu() -> Result<Value> {
    let entries = menu_order(collect_entries(true, false)?);
    if entries.is_empty() {
        return Ok(json!({"content": "  no runs yet — gray subagents run 'task' to start one"}));
    }
    let running = entries
        .iter()
        .filter(|e| {
            matches!(
                e.row.state,
                AgentState::Running { .. } | AgentState::WaitingQuota { .. }
            )
        })
        .count();
    let rows: Vec<AgentRow> = entries.iter().map(|e| e.row.clone()).collect();
    let mut text = render_menu(&rows);
    text.push_str(&format!(
        "\n  N|NAME open · view N · steer N '…'{}",
        if running > 0 { " · stop N|all" } else { "" }
    ));
    Ok(json!({"content": text}))
}

/// The session file a `open`/`/resume` needs: present once the child has
/// started its first turn, gone only if sessions were pruned.
fn session_file(session: &str) -> Option<PathBuf> {
    if session.is_empty() {
        return None;
    }
    let path = home()
        .ok()?
        .join("sessions")
        .join(format!("{session}.jsonl"));
    path.is_file().then_some(path)
}

/// The `open` card: what the run is doing and the one next action. Running
/// runs steer (their session is lock-held — `/resume` refuses); finished
/// runs carry a real resumable session — the opencode/CC child-session
/// model — so the card hands over `/resume <sid>` verbatim.
fn open_card(name: &str, status: &str, session: &str, managed: bool) -> Value {
    let head = format!("⬢ {name} — {status}");
    let mut hints: Vec<String> = Vec::new();
    if matches!(status, "running" | "stopping" | "queued") {
        if managed {
            hints.push(format!("steer {name} '…' · view {name} · stop {name}"));
        } else {
            hints.push(format!("view {name} — transcript · stop {name}"));
        }
        if !session.is_empty() {
            hints.push(format!("/resume {session} — refuses while the run is live"));
        }
    } else if session_file(session).is_some() {
        hints.push(format!("/resume {session} · steer {name} '…' continues it"));
    } else {
        hints.push(format!(
            "view {name} — transcript tail{}",
            if !session.is_empty() {
                " · session file is gone"
            } else {
                ""
            }
        ));
    }
    let body = hints
        .iter()
        .map(|h| format!("  {h}"))
        .collect::<Vec<_>>()
        .join("\n");
    json!({"content": format!("{head}\n{body}")})
}

/// `open NAME|N|SLUG`: first this session's menu rows; then a bare session
/// slug; then any managed run in the registry (another session's runs are
/// still enterable — they are sessions too).
fn open(target: &str) -> Result<Value> {
    let entries = menu_order(collect_entries(true, false)?);
    if let Some(entry) = resolve_entry(&entries, target) {
        return Ok(open_card(
            &entry.row.name,
            &entry.status,
            &entry.session,
            entry.managed,
        ));
    }
    if session_file(target).is_some() {
        return Ok(
            json!({"content": format!("⬢ {target}\n  /resume {target} — opens that session")}),
        );
    }
    let detail = backend("status", json!({"run_id": target}), None, None)?;
    let name = detail["name"]
        .as_str()
        .filter(|n| !n.is_empty())
        .map(str::to_owned)
        .unwrap_or_else(|| target.to_string());
    Ok(open_card(
        &name,
        detail["status"].as_str().unwrap_or("lost"),
        detail["child_session"]
            .as_str()
            .filter(|_| detail["host"].is_null())
            .unwrap_or(""),
        true,
    ))
}

const MAX_FILES: usize = 8;

pub(crate) fn rooted(cwd: &str, files: Vec<PathBuf>) -> Result<Vec<PathBuf>> {
    let base = std::env::current_dir()?.join(cwd);
    Ok(files.into_iter().map(|file| base.join(file)).collect())
}

fn file_word(path: &std::path::Path) -> Result<String> {
    let path = path
        .to_str()
        .with_context(|| format!("{} is not a UTF-8 path", path.display()))?;
    if path
        .chars()
        .all(|c| c.is_alphanumeric() || "/\\:._-~+=@".contains(c))
    {
        return Ok(path.to_string());
    }
    let path = if cfg!(windows) {
        format!("/{}", path.replace('\\', "/"))
    } else {
        path.to_string()
    };
    let mut word = String::from("file://");
    for b in path.bytes() {
        if b.is_ascii_alphanumeric() || b"/:._-~".contains(&b) {
            word.push(b as char);
        } else {
            word.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(word)
}

fn with_files(message: &str, files: &[PathBuf]) -> Result<String> {
    if files.is_empty() {
        return Ok(message.to_string());
    }
    anyhow::ensure!(
        files.len() <= MAX_FILES,
        "a message carries at most {MAX_FILES} files"
    );
    let mut text = message.trim_end().to_string();
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str("Attached files:");
    for file in files {
        anyhow::ensure!(file.is_file(), "{} is not a file", file.display());
        text.push('\n');
        text.push_str(&file_word(file)?);
    }
    Ok(text)
}

/// `chat NAME|N 'msg'` — a follow-up into the run's own child session.
/// On a live run it queues (lands between turns); on a finished run the
/// supervisor revives the child session — exactly how opencode resumes a
/// subagent session and how Claude Code messages a background task.
/// Raw `gray -p` workers have no supervisor: there is nothing to queue
/// into, so chat says so instead of steering into the void.
pub(crate) fn chat(
    target: &str,
    message: Vec<String>,
    files: &[PathBuf],
    sid: Option<&str>,
) -> Result<Value> {
    let text = with_files(&message.join(" "), files)?;
    let teamed = std::env::var_os("GRAY_SUBAGENTS_RUN").is_some() && !text.trim().is_empty();
    let entries = match teamed {
        true => Vec::new(),
        false => menu_order(collect_entries(true, false)?),
    };
    let entry = resolve_entry(&entries, target).map(|e| {
        (
            e.target.clone(),
            e.row.name.clone(),
            e.status.clone(),
            e.session.clone(),
            e.managed,
        )
    });
    let steer = |rid: &str| {
        let mut args = json!({"run_id": rid, "message": text, "files": !files.is_empty()});
        if let Some(id) = sid.filter(|s| !s.is_empty()) {
            args["session"] = json!({"id": id});
        }
        backend("steer", args, None, None)
    };
    if let Some((rid, name, status, session, managed)) = entry {
        if message.is_empty() && files.is_empty() {
            return Ok(open_card(&name, &status, &session, managed));
        }
        if !managed {
            anyhow::bail!(
                "{name} is a raw gray -p worker — no run record to steer through;                  {} once it exits",
                if session.is_empty() {
                    "its session slug was not captured".to_string()
                } else {
                    format!("/resume {session}")
                }
            );
        }
        return steer(&rid);
    }
    if message.is_empty() && files.is_empty() {
        anyhow::bail!("steer needs a target and a message — steer NAME 'follow-up'");
    }
    steer(target)
}

/// Interpreter for the bundled supervisor: `python3` on unix; elsewhere the
/// first of python3/python/py on PATH (Windows has no python3 alias — `py`
/// is the installed launcher), keeping "python3" as the fallback so the
/// spawn error names what it looked for.
fn python_program() -> &'static str {
    #[cfg(unix)]
    {
        "python3"
    }
    #[cfg(not(unix))]
    {
        for cand in ["python3", "python", "py"] {
            if on_path(cand) {
                return cand;
            }
        }
        "python3"
    }
}

/// `name` executable resolvable on PATH, PATHEXT-aware on Windows.
#[cfg(not(unix))]
fn on_path(name: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    let pathext = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
    std::env::split_paths(&paths).any(|d| {
        d.join(name).is_file()
            || pathext
                .split(';')
                .any(|e| !e.trim().is_empty() && d.join(format!("{name}{}", e.trim())).is_file())
    })
}

/// /proc/<pid>/stat fields after the comm: index 1 is ppid, index 19 is the
/// starttime clock tick (the birth check supervisors use).
fn proc_stat(pid: u64) -> Option<Vec<String>> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let tail = stat.rsplit_once(") ").map(|(_, t)| t)?;
    let fields: Vec<String> = tail.split_whitespace().map(str::to_owned).collect();
    (fields.first().map(String::as_str) != Some("Z")).then_some(fields)
}

fn ppid_of(pid: u64) -> Option<u64> {
    proc_stat(pid)?.get(1)?.parse().ok()
}

fn start_ticks(pid: u64) -> Option<u64> {
    proc_stat(pid)?.get(19)?.parse().ok()
}

fn proc_argv(pid: u64) -> Option<Vec<String>> {
    let cmdline = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let argv: Vec<String> = cmdline
        .split(|b| *b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect();
    (!argv.is_empty()).then_some(argv)
}

fn exe_basename(argv: &[String]) -> &str {
    argv.first()
        .and_then(|e| std::path::Path::new(e).file_name())
        .and_then(|s| s.to_str())
        .unwrap_or("")
}

/// The task text of a `gray -p` invocation, or None when argv carries no
/// prompt flag (interactive TUI, subcommands, plugin calls).
fn gray_p_prompt(argv: &[String]) -> Option<String> {
    if exe_basename(argv) != "gray" {
        return None;
    }
    for (i, arg) in argv.iter().enumerate().skip(1) {
        if arg == "-p" || arg == "--prompt" {
            return Some(argv.get(i + 1).cloned().unwrap_or_default());
        }
        if let Some(v) = arg
            .strip_prefix("--prompt=")
            .or_else(|| arg.strip_prefix("-p="))
        {
            return Some(v.into());
        }
        if arg.len() > 2
            && let Some(v) = arg.strip_prefix("-p")
        {
            return Some(v.into());
        }
    }
    None
}

/// The session's interactive gray process: nearest ancestor that is `gray`
/// without a prompt flag. The widget/command sidecars are spawned by it, so
/// any process sharing it as an ancestor belongs to this session.
pub(crate) fn session_root() -> Option<u64> {
    let mut pid = std::process::id() as u64;
    let mut hops = 0;
    while let Some(ppid) = ppid_of(pid) {
        if ppid <= 1 || hops > 64 {
            return None;
        }
        if proc_argv(ppid)
            .is_some_and(|argv| exe_basename(&argv) == "gray" && gray_p_prompt(&argv).is_none())
        {
            return Some(ppid);
        }
        pid = ppid;
        hops += 1;
    }
    None
}

/// Worker processes belong to a session when the session's interactive gray
/// is one of their ancestors — run-all.sh subshells and mcp sidecars both
/// keep that lineage. No root (manual CLI invocation) matches no workers.
fn visible_in_session(pid: u64) -> bool {
    let Some(root) = session_root() else {
        return false;
    };
    let mut cur = pid;
    let mut hops = 0;
    while let Some(ppid) = ppid_of(cur) {
        if ppid == root {
            return true;
        }
        if ppid <= 1 || hops > 64 {
            return false;
        }
        cur = ppid;
        hops += 1;
    }
    false
}

/// A `gray -p` worker adopted from /proc: everything the row needs plus the
/// identity fields `stop`/`view` resolve names against.
struct ForeignWorker {
    pid: u64,
    name: String,
    task: String,
    elapsed: f64,
    cwd_base: String,
    session: Option<String>,
    model: String,
    activity: String,
}

/// The session id (slug) a process holds open: `~/.gray/sessions/<id>.open`
/// is flock-held for the session's life, so it shows up under /proc/<pid>/fd.
/// Owning session of a process tree: the exported GRAY_SESSION_ID marker
/// first (the root session the tree belongs to), then the process's own
/// held session via `own_session_of_pid` for pre-env spawns.
pub(crate) fn session_of_pid(pid: u64) -> Option<String> {
    env_value(pid, "GRAY_SESSION_ID").or_else(|| own_session_of_pid(pid))
}

/// The session a call acts for, resolved the same way everywhere: the explicit
/// wire session id, then this process's exported GRAY_SESSION_ID (which survives
/// orphaning, e.g. `(gray subagents run ... &)` reparented to init), then the
/// process-tree walk. An exported-but-empty marker means the caller cleared it
/// on purpose — the process is session-less and the walk must not re-attach it.
/// Mirrored by `owner_session` in `mod` — keep them in step.
pub(crate) fn owner_session(explicit: Option<&str>) -> Option<String> {
    explicit
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| match std::env::var("GRAY_SESSION_ID") {
            Ok(sid) if !sid.is_empty() => Some(sid),
            Ok(_) => None,
            Err(_) => session_root().and_then(session_of_pid),
        })
}

/// The session id a process holds open itself: `~/.gray/sessions/<id>.open`
/// is flock-held for the session's life, so it shows up under /proc/<pid>/fd.
fn own_session_of_pid(pid: u64) -> Option<String> {
    for entry in std::fs::read_dir(format!("/proc/{pid}/fd")).ok()?.flatten() {
        let Ok(target) = std::fs::read_link(entry.path()) else {
            continue;
        };
        let in_sessions = target
            .parent()
            .is_some_and(|p| p.file_name().is_some_and(|n| n == "sessions"));
        if !in_sessions {
            continue;
        }
        let Some(name) = target.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        let name = name.strip_suffix(" (deleted)").unwrap_or(name);
        if let Some(id) = name
            .strip_suffix(".open")
            .or_else(|| name.strip_suffix(".jsonl"))
            && !id.is_empty()
        {
            return Some(id.to_string());
        }
    }
    None
}

/// One `K=V` from a live process's environment (`/proc/<pid>/environ`).
fn env_value(pid: u64, key: &str) -> Option<String> {
    let raw = std::fs::read(format!("/proc/{pid}/environ")).ok()?;
    let prefix = format!("{key}=");
    raw.split(|b| *b == 0)
        .filter_map(|kv| std::str::from_utf8(kv).ok())
        .find_map(|kv| kv.strip_prefix(&prefix))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(str::to_owned)
}

fn now_epoch() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

/// `45s`, `2m18s`, `1h3m` — compact elapsed for the stats segment.
fn fmt_elapsed(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    if s < 60 {
        format!("{s}s")
    } else if s < 3600 {
        format!("{}m{:02}s", s / 60, s % 60)
    } else {
        format!("{}h{}m", s / 3600, (s % 3600) / 60)
    }
}

/// One-line summary of a session-transcript tool call, mirroring the
/// managed-run `describe_row` voice (`read src/foo.rs`, `$ cargo test`).
fn tool_summary(name: &str, args: &Value) -> String {
    let str_arg = |key: &str| args[key].as_str().unwrap_or("");
    let first_line = |v: &str| v.lines().next().unwrap_or("").trim().to_string();
    let home_dir = std::env::var_os("HOME")
        .map(|h| h.to_string_lossy().into_owned())
        .unwrap_or_default();
    let short_path = |v: &str| {
        if !home_dir.is_empty() && v.starts_with(&home_dir) {
            format!("~{}", &v[home_dir.len()..])
        } else {
            v.to_string()
        }
    };
    let text = match name {
        "bash" | "exec" | "shell" => format!("$ {}", first_line(str_arg("command"))),
        "read" => format!("read {}", short_path(str_arg("file_path"))),
        "edit" => format!("edit {}", short_path(str_arg("file_path"))),
        "write" => format!("write {}", short_path(str_arg("file_path"))),
        "grep" => format!("grep {}", first_line(str_arg("pattern"))),
        "glob" | "find_file_by_name" | "find" => {
            format!("find {}", first_line(str_arg("pattern")))
        }
        "web_search" => format!("web search: {}", first_line(str_arg("query"))),
        other => {
            let compact = serde_json::to_string(args).unwrap_or_default();
            let compact = compact.trim_matches(|c| c == '{' || c == '}');
            format!("{other} {}", compact.chars().take(60).collect::<String>())
        }
    };
    text.chars().take(100).collect()
}

/// The last thing a session transcript records: most recent tool call, or
/// "replying" when the child is drafting text. Reads at most the tail 64 KiB.
fn session_activity(sid: &str) -> Option<String> {
    let path = home().ok()?.join("sessions").join(format!("{sid}.jsonl"));
    use std::io::{Read, Seek, SeekFrom};
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(64 * 1024)))
        .ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let buf = String::from_utf8_lossy(&buf);
    let mut activity = None;
    for line in buf.lines() {
        let Ok(entry) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        let role = entry["message"]["role"].as_str().unwrap_or("");
        let Some(content) = entry["message"]["content"].as_array() else {
            continue;
        };
        // Text and tool_use share one assistant message — the text is the
        // preamble to the call, so a live tool always wins "replying".
        let mut tool = None;
        for part in content {
            if part["type"].as_str() == Some("tool_use") {
                tool = Some(tool_summary(
                    part["name"].as_str().unwrap_or("tool"),
                    &part["args"],
                ));
            }
        }
        if tool.is_some() {
            activity = tool;
            continue;
        }
        if role == "assistant"
            && content.iter().any(|p| {
                p["type"].as_str() == Some("text")
                    && !p["text"].as_str().unwrap_or("").trim().is_empty()
            })
        {
            activity = Some("replying".into());
        }
    }
    activity
}

/// The `"model"` field of a session header (first jsonl line), short form.
fn session_model(sid: &str) -> Option<String> {
    let path = home().ok()?.join("sessions").join(format!("{sid}.jsonl"));
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut buf = vec![0u8; 2048];
    let n = file.read(&mut buf).ok()?;
    let first = std::str::from_utf8(&buf[..n]).ok()?.lines().next()?;
    let header: Value = serde_json::from_str(first).ok()?;
    header["model"]
        .as_str()
        .map(|m| m.rsplit('/').next().unwrap_or(m).to_string())
        .filter(|m| !m.is_empty())
}

/// Start window for a running record: the host writes ~/.gray/running/<pid>.json a
/// few seconds after its process is born, so a genuine record's `started` sits
/// just after the process's birth. Anything outside is a stale record whose pid
/// was recycled.
const RECORD_START_WINDOW: std::ops::RangeInclusive<f64> = -5.0..=60.0;

/// When a process was born, in epoch seconds (boot time + starttime ticks).
fn proc_birth_epoch(pid: u64) -> Option<f64> {
    let btime = std::fs::read_to_string("/proc/stat")
        .ok()?
        .lines()
        .find_map(|l| l.strip_prefix("btime ")?.trim().parse::<f64>().ok())?;
    Some(btime + start_ticks(pid)? as f64 / 100.0)
}

/// Running records keyed by pid, kept only while the pid still belongs to the
/// process that wrote them. A record outlives its process (kill -9 skips the
/// cleanup) and the pid can be recycled to an unrelated process: such a record
/// must neither describe that process nor lend it an owner.
fn current_running_records() -> std::collections::HashMap<u64, Value> {
    let mut out = std::collections::HashMap::new();
    let Ok(dir) = home()
        .map(|h| h.join("running"))
        .and_then(|d| std::fs::read_dir(d).map_err(|e| e.into()))
    else {
        return out;
    };
    for entry in dir.flatten() {
        let Ok(raw) = std::fs::read(entry.path()) else {
            continue;
        };
        let Ok(row) = serde_json::from_slice::<Value>(&raw) else {
            continue;
        };
        let (Some(pid), Some(started)) = (row["pid"].as_u64(), row["started"].as_f64()) else {
            continue;
        };
        let current = proc_birth_epoch(pid)
            .is_some_and(|born| RECORD_START_WINDOW.contains(&(started - born)));
        if current {
            out.insert(pid, row);
        }
    }
    out
}

/// Owner identity of a process: its exported GRAY_SESSION_ID (every supervised
/// child carries its owner's), else the running record's owner, else the
/// record's session. `None` only when the process carries no identity at all.
fn worker_identity(pid: u64, row: Option<&Value>) -> Option<String> {
    env_value(pid, "GRAY_SESSION_ID")
        .filter(|s| !s.is_empty())
        .or_else(|| {
            let row = row?;
            ["owner", "session"]
                .iter()
                .find_map(|k| row[*k].as_str().filter(|s| !s.is_empty()))
                .map(str::to_string)
        })
}

/// Whether a raw worker shows in this viewer's panel. A process with an owner
/// identity is shown only to that owner, never by lineage: an orphaned or
/// recycled process can sit under any tree. Lineage to the viewer's session
/// decides only for a process with no identity at all.
fn adopt_worker(viewer: Option<&str>, identity: Option<&str>, in_lineage: bool) -> bool {
    match identity {
        Some(owner) => viewer == Some(owner),
        None => in_lineage,
    }
}

/// `gray -p` workers no run record owns: mcp `gray_prompt` children and plain
/// scripted fan-outs never register, so the widget adopts them by scanning
/// /proc. Managed children are excluded by pid. Adoption follows the owner
/// (`adopt_worker`); `scoped = false` (`--all`) adopts everything. A worker's
/// name is its GRAY_AGENT_NAME env (set by the spawner — `gray_prompt --name`,
/// scripts), else its session slug (`<id>.open` held by the process), else
/// `worker-<pid>`.
fn foreign_scan(managed: &std::collections::HashSet<u64>, scoped: bool) -> Vec<ForeignWorker> {
    let mut workers = Vec::new();
    let Some(uptime) = std::fs::read_to_string("/proc/uptime")
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<f64>().ok())
    else {
        return workers;
    };
    let self_pid = std::process::id() as u64;
    let Ok(proc_dir) = std::fs::read_dir("/proc") else {
        return workers;
    };
    let viewer = owner_session(None);
    let records = current_running_records();
    let adopted = |pid: u64, row: Option<&Value>| {
        // Housekeeping workers (memory distiller, etc.) mark themselves
        // GRAY_HIDDEN_WORKER=1: they are plumbing, not subagents, and never
        // show in the panel — not even under --all.
        if env_value(pid, "GRAY_HIDDEN_WORKER").as_deref() == Some("1") {
            return false;
        }
        !scoped || {
            let identity = worker_identity(pid, row);
            let lineage = identity.is_none() && visible_in_session(pid);
            adopt_worker(viewer.as_deref(), identity.as_deref(), lineage)
        }
    };
    for entry in proc_dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|s| s.parse::<u64>().ok())
        else {
            continue;
        };
        if pid == self_pid || managed.contains(&pid) {
            continue;
        }
        let Some(argv) = proc_argv(pid) else { continue };
        let Some(prompt) = gray_p_prompt(&argv) else {
            continue;
        };
        if !adopted(pid, records.get(&pid)) {
            continue;
        }
        let task: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        let elapsed = start_ticks(pid)
            .map(|t| (uptime - t as f64 / 100.0).max(0.0))
            .unwrap_or(0.0);
        let cwd_base = std::fs::read_link(entry.path().join("cwd"))
            .ok()
            .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_else(|| "?".into());
        let session = own_session_of_pid(pid);
        let name = env_value(pid, "GRAY_AGENT_NAME")
            .or_else(|| session.clone())
            .unwrap_or_else(|| format!("worker-{pid}"));
        let model = session
            .as_deref()
            .and_then(session_model)
            .unwrap_or_default();
        let activity = session
            .as_deref()
            .and_then(session_activity)
            .unwrap_or_else(|| "starting…".into());
        workers.push(ForeignWorker {
            pid,
            name,
            task,
            elapsed,
            cwd_base,
            session,
            model,
            activity,
        });
    }
    // Self-registered `gray -p` workers: the host writes
    // ~/.gray/running/<pid>.json on startup (removed on exit), so a worker
    // that never went through a spawn tool is discoverable without argv
    // archaeology. Only current records count (see current_running_records).
    for (&pid, row) in &records {
        if pid == self_pid
            || managed.contains(&pid)
            || workers.iter().any(|w| w.pid == pid)
            || !adopted(pid, Some(row))
        {
            continue;
        }
        let session = row["session"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_string);
        let elapsed = row["started"]
            .as_f64()
            .map(|t| {
                (std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_secs_f64())
                    .unwrap_or(0.0)
                    - t)
                    .max(0.0)
            })
            .unwrap_or(0.0);
        let cwd_base = row["cwd"]
            .as_str()
            .and_then(|c| c.rsplit('/').next())
            .filter(|s| !s.is_empty())
            .unwrap_or("?")
            .to_string();
        workers.push(ForeignWorker {
            pid,
            name: row["name"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .unwrap_or_else(|| format!("worker-{pid}")),
            task: row["task"].as_str().unwrap_or_default().to_string(),
            elapsed,
            cwd_base,
            model: row["model"].as_str().unwrap_or_default().to_string(),
            activity: session
                .as_deref()
                .and_then(session_activity)
                .unwrap_or_else(|| "starting…".into()),
            session,
        });
    }
    workers.sort_by(|a, b| a.elapsed.total_cmp(&b.elapsed));
    workers
}

fn managed_pids() -> std::collections::HashSet<u64> {
    let mut out = std::collections::HashSet::new();
    let Ok(dir) = home().map(|h| h.join("subagents/runs")) else {
        return out;
    };
    for job in runs::rows(&dir).unwrap_or_default() {
        let Some(pid) = job["child_pid"].as_u64() else {
            continue;
        };
        let owned = match job["child_birth"].as_str() {
            Some(birth) => start_ticks(pid).map(|t| t.to_string()).as_deref() == Some(birth),
            None => true,
        };
        if owned {
            out.insert(pid);
        }
    }
    out
}

/// Live descendants of root_pid via /proc ppid links. Scanned BEFORE the
/// root is signalled — ppid links die with it, and orphaned plugin
/// sidecars (a worker carries ~a dozen) would otherwise linger.
fn descendants_of(root_pid: u64) -> Vec<u64> {
    let mut children: std::collections::HashMap<u64, Vec<u64>> = std::collections::HashMap::new();
    if let Ok(dir) = std::fs::read_dir("/proc") {
        for entry in dir.flatten() {
            let Ok(pid) = entry.file_name().to_string_lossy().parse::<u64>() else {
                continue;
            };
            if let Some(ppid) = ppid_of(pid) {
                children.entry(ppid).or_default().push(pid);
            }
        }
    }
    let mut out = Vec::new();
    let mut stack: Vec<u64> = children.get(&root_pid).cloned().unwrap_or_default();
    while let Some(pid) = stack.pop() {
        out.push(pid);
        stack.extend(children.get(&pid).cloned().unwrap_or_default());
    }
    out
}

/// Signal a pid's process group first, the lone pid when it leads no
/// group — the supervisor's kill_tree semantics for unmanaged workers.
#[cfg(unix)]
fn signal_proc_or_group(pid: u64, sig: &str) {
    let grouped = Command::new("kill")
        .args([sig, &format!("-{pid}")])
        .status()
        .map(|s| s.success())
        .unwrap_or(false);
    if !grouped {
        let _ = Command::new("kill").args([sig, &pid.to_string()]).status();
    }
}

#[cfg(windows)]
fn signal_proc_or_group(pid: u64, _sig: &str) {
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID"])
        .arg(pid.to_string())
        .status();
}

pub(crate) fn foreign_stop(rid: &str) -> Option<Value> {
    let worker = foreign_scan(&managed_pids(), owner_session(None).is_some())
        .into_iter()
        .find(|w| w.name == rid || w.pid.to_string() == rid || w.session.as_deref() == Some(rid))?;
    let mut tree = descendants_of(worker.pid);
    tree.insert(0, worker.pid);
    for pid in &tree {
        signal_proc_or_group(*pid, "-TERM");
    }
    for _ in 0..20 {
        if proc_stat(worker.pid).is_none() {
            return Some(json!({"content": format!("killed worker {}", worker.name)}));
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    for pid in &tree {
        signal_proc_or_group(*pid, "-KILL");
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    Some(json!({"content": if proc_stat(worker.pid).is_none() {
        format!("killed worker {} (SIGKILL)", worker.name)
    } else {
        format!("worker {} did not exit after SIGKILL", worker.name)
    }}))
}

const EFFORTS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

/// A context ceiling as GRAY_COMPACT_AT takes it: "auto", or a token count
/// like "90k" / "300k" / "1.5m" / "90000" — normalized to lowercase. The
/// supervisor twin is `clean_context` in mod; both must agree.
pub(crate) fn check_context(value: &str) -> Result<String> {
    let v = value.trim().to_lowercase();
    if v == "auto" {
        return Ok(v);
    }
    let digits = v.strip_suffix(['k', 'm']).unwrap_or(&v);
    let mut parts = digits.split('.');
    let number = matches!(parts.next(), Some(p) if !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts
            .next()
            .is_none_or(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
        && parts.next().is_none();
    let positive = digits.parse::<f64>().is_ok_and(|n| n > 0.0);
    anyhow::ensure!(
        number && positive,
        "context must be 'auto' or a token count like 90k, 300k, 1m"
    );
    Ok(v)
}

pub(crate) fn check_effort(effort: &str) -> Result<String> {
    let value = effort.trim().to_lowercase();
    anyhow::ensure!(
        EFFORTS.contains(&value.as_str()),
        "effort must be one of: {}",
        EFFORTS.join(", ")
    );
    Ok(value)
}

/// Resolve a `--model` value against the caches under $GRAY_HOME; the rules
/// live in `model_catalog::resolve_model` (shared with the `mod` supervisor).
pub(crate) fn resolve_model(spec: &str) -> Result<String> {
    model_catalog::resolve_model(spec, &home()?)
}

fn default_is_remote() -> bool {
    let places = || -> Option<Value> {
        serde_json::from_slice(&std::fs::read(home().ok()?.join("places.json")).ok()?).ok()
    };
    places().is_some_and(|p| {
        p["default"]
            .as_str()
            .is_some_and(|d| !matches!(d, "" | "local"))
    })
}

pub(crate) fn model_for(spec: &str, host: Option<&str>) -> Result<String> {
    match host {
        Some(host) if host != "local" => Ok(spec.to_string()),
        None if default_is_remote() => Ok(spec.to_string()),
        _ => resolve_model(spec),
    }
}

const USAGE: &str = "Subagents: spawn with `kit subagent_spawn`, never `gray subagents run`. Fan independent work out with `tasks` (1-8). A finished child's report arrives as your next message: end your turn instead of polling with `kit subagent_check`. `kit subagent_message` steers a running child or gives an idle named one more work, `kit subagent_stop` ends. Subagents can start their own subagents and message each other by name. Pass a descriptive `name`; omit `model` to inherit the session's model, or prefix with a connected provider (`provider/model`, e.g. `openai/gpt-6.2-sol`) when routing across providers. Set `isolation: worktree` when parallel runs edit one repo, and pass `cwd: <repo>` when this session's cwd is not that repo — a worktree is cut from `cwd` (default: this session's cwd) and a non-repo base fails before the child starts. Runs are detached and outlive this session. The `gray subagents` CLI is the fallback; `--help` documents it.";

const USAGE_DETAIL: &str = include_str!("../AGENTS.md");

/// JSON rows for the host's agents panel: the same entries the text menu
/// numbers, plus the session/target fields its actions need.
fn entries_json(all: bool, running: bool) -> Result<Value> {
    let mut entries = menu_order(collect_entries(true, all)?);
    if running {
        entries.retain(|e| {
            matches!(
                e.status.as_str(),
                "running" | "stopping" | "waiting" | "queued"
            )
        });
    }
    let rows: Vec<Value> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let running = matches!(
                e.row.state,
                AgentState::Running { .. } | AgentState::WaitingQuota { .. }
            );
            let activity = match &e.row.state {
                AgentState::Running { activity } => activity.clone(),
                AgentState::WaitingQuota { reset_in } => quota_note(reset_in),
                _ => String::new(),
            };
            let error = match &e.row.state {
                AgentState::Failed { error } => error.clone(),
                _ => String::new(),
            };
            json!({
                "i": i + 1,
                "name": e.row.name,
                "task": e.row.description,
                "icon": state_icon(&e.row.state),
                "status": e.status,
                "stats": if e.row.model.is_empty() {
                    e.row.stats.clone()
                } else {
                    format!("{} · {}", e.row.stats, e.row.model)
                },
                "activity": activity,
                "session": e.session,
                "owner": e.owner,
                "parent": e.parent,
                "model": e.model,
                "provider": e.provider,
                "effort": e.effort,
                "host": e.host,
                "target": e.target,
                "managed": e.managed,
                "running": running,
                "resumable": session_file(&e.session).is_some(),
                "error": error,
            })
        })
        .collect();
    Ok(json!({"entries": rows}))
}

fn places(args: &[String]) -> Result<Command> {
    let mut cmd = Command::new(python_program());
    cmd.arg(runtime()?).arg("--places").args(args);
    cmd.env("GRAY_HOME", home()?);
    Ok(cmd)
}

fn execute(action: Action, session: Option<&Value>) -> Result<Value> {
    match action {
        Action::Places { args } => {
            anyhow::ensure!(
                args.first().is_none_or(|a| a != "up"),
                "starting a machine takes minutes: run `gray subagents places up NAME` in a terminal"
            );
            let out = places(&args)?.stdin(Stdio::null()).output()?;
            let text = [out.stdout, out.stderr].concat();
            Ok(json!({"text": String::from_utf8_lossy(&text)}))
        }
        Action::Settings {
            model,
            effort,
            context,
            max_running,
        } => settings(model, max_running, effort, context),
        Action::Run {
            task,
            model,
            effort,
            context,
            name,
            tools,
            approve,
            isolation,
            cwd,
            host,
            max_phases,
        } => {
            let mut args = json!({"task":task.join(" ")});
            if let Some(cwd) = cwd {
                args["cwd"] = json!(cwd);
            }
            if let Some(tools) = tools {
                args["tools"] = json!(tools);
            }
            if let Some(approve) = approve {
                args["approve"] = json!(approve);
            }
            if let Some(isolation) = isolation {
                anyhow::ensure!(isolation == "worktree", "isolation must be 'worktree'");
                args["isolation"] = json!(isolation);
            }
            if let Some(max_phases) = max_phases {
                args["max_phases"] = json!(max_phases);
            }
            if let Some(model) = model {
                args["model"] = json!(model_for(&model, host.as_deref())?);
            }
            if let Some(host) = host {
                args["host"] = json!(host);
            }
            if let Some(effort) = effort {
                args["effort"] = json!(check_effort(&effort)?);
            }
            if let Some(context) = context {
                args["context"] = json!(check_context(&context)?);
            }
            if let Some(name) = name {
                args["name"] = json!(name);
            }
            // Owner: the wire session (its id may be empty), then env, then the
            // process tree. The object always travels so the cwd survives.
            let mut owner = session
                .filter(|s| s.is_object())
                .cloned()
                .unwrap_or_else(|| json!({}));
            if let Some(sid) = owner_session(owner["id"].as_str()) {
                owner["id"] = json!(sid);
            }
            args["session"] = owner;
            backend("run", args, None, None)
        }
        Action::Steer {
            run_id,
            message,
            attach,
        } => {
            let cwd = session.and_then(|s| s["cwd"].as_str()).unwrap_or("");
            chat(&menu_target(&run_id), message, &rooted(cwd, attach)?, None)
        }
        Action::Set {
            run_id,
            model,
            effort,
        } => {
            let mut args = json!({"run_id": menu_target(&run_id)});
            if let Some(model) = model {
                args["model"] = json!(resolve_model(&model)?);
            }
            if let Some(effort) = effort {
                args["effort"] = json!(check_effort(&effort)?);
            }
            let sid = owner_session(session.and_then(|s| s["id"].as_str())).unwrap_or_default();
            args["session"] = json!({"id": sid});
            backend("set", args, None, None)
        }
        Action::Entries { all, running } => entries_json(all, running),
        Action::Menu => menu(),
        Action::Open { target } => open(&target),
        Action::Status {
            run_id: None,
            all: false,
        } => {
            let mut v = menu()?;
            let cwd = std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();
            let notices = backend("notices", json!({"cwd": cwd}), None, None)
                .ok()
                .and_then(|n| n["text"].as_str().map(str::to_owned))
                .unwrap_or_default();
            if !notices.is_empty() {
                let c = v["content"].as_str().unwrap_or_default().to_string();
                v["content"] = json!(format!("{notices}\n\n{c}"));
            }
            Ok(v)
        }
        Action::Status { run_id, all } => backend(
            "status",
            json!({"run_id": run_id.map(|t| menu_target(&t)), "all": all,
                    "session": {"id": owner_session(session.and_then(|s| s["id"].as_str())).unwrap_or_default()}}),
            None,
            None,
        ),
        Action::View { target, lines } => backend(
            "view",
            json!({"run_id": menu_target(target.as_deref().unwrap_or("last")),"lines":lines}),
            None,
            None,
        ),
        Action::Stop { run_id, global } => {
            let rid = run_id
                .map(|t| menu_target(&t))
                .unwrap_or_else(|| "mine".to_string());
            match (rid != "all" && rid != "mine")
                .then(|| foreign_stop(&rid))
                .flatten()
            {
                Some(v) => Ok(v),
                None => {
                    let sid =
                        owner_session(session.and_then(|s| s["id"].as_str())).unwrap_or_default();
                    backend(
                        "stop",
                        json!({"run_id": rid, "global": global, "session": {"id": sid}}),
                        None,
                        None,
                    )
                }
            }
        }
        Action::Widget { demo, offset } => widget(demo, offset),
        Action::Manifest => Ok(manifest(&parts())),
    }
}
fn present(v: &Value) -> String {
    if let Some(text) = v["content"].as_str() {
        return text.to_string();
    }
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

fn continued_from(sid: &str) -> Option<(String, u64)> {
    let path = home().ok()?.join("sessions").join(format!("{sid}.jsonl"));
    let file = io::BufReader::new(std::fs::File::open(path).ok()?);
    let first = file
        .lines()
        .map_while(Result::ok)
        .filter_map(|line| serde_json::from_str::<Value>(&line).ok())
        .find(|row| row["message"]["role"] == "user")?;
    let text = first["message"]["content"]
        .as_array()?
        .iter()
        .find_map(|block| block["text"].as_str())?;
    let line = text.lines().next()?.strip_suffix('.')?;
    let source = match line.strip_prefix("Continue from chat ") {
        Some(id) => id,
        None => {
            line.strip_prefix("Continue from the \"")?
                .strip_suffix(')')?
                .rsplit_once("\" chat (")?
                .1
        }
    };
    Some((source.to_string(), first["timestamp"].as_u64()?))
}

fn adopt_continued_runs(sid: &str) -> bool {
    let Some((source, before_ms)) = continued_from(sid) else {
        return true;
    };
    backend(
        "adopt",
        json!({"source": source, "before_ms": before_ms, "session": {"id": sid}}),
        None,
        None,
    )
    .is_ok_and(|v| v["done"] == true)
}

fn sidecar() -> Result<()> {
    let parts = parts();
    let mut adoption_checked: Option<String> = None;
    for line in io::stdin().lock().lines() {
        let Ok(req) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        if req["method"] == "plugin/shutdown" {
            break;
        }
        if req.get("id").is_none() {
            continue;
        }
        // Folded-in subagent tools (subagent_* names, legacy aliases included) and the /rlm command.
        if req["method"].as_str() == Some("tool/call")
            && agents::is_subagent_tool(req["params"]["name"].as_str().unwrap_or(""))
        {
            let (result, frames) = agents::handle_tool(&req["params"]);
            for f in frames {
                println!("{f}");
            }
            println!("{}", json!({"id": req["id"], "result": result}));
            io::stdout().flush()?;
            continue;
        }
        // Folded-in gray-narrow surface: its hooks/tools/commands go straight
        // to the narrow module's own dispatcher (it emits a full reply).
        // tool/call only owns narrow_delegate — any other name falls through
        // to "method not found" instead of running a narrowed spawn.
        if req["method"].as_str() == Some("tool/before")
            || (req["method"].as_str() == Some("tool/call")
                && req["params"]["name"].as_str() == Some("narrow_delegate"))
        {
            let (reply, _) = narrow::handle_narrow(&req);
            if let Some(reply) = reply {
                println!("{reply}");
                io::stdout().flush()?;
            }
            continue;
        }
        // Asking a second model takes up to 24 seconds, so it waits on a thread
        // of its own and the chat's subagents keep answering.
        if parts.on("advisor")
            && req["method"] == "command/run"
            && req["params"]["name"] == "/advise"
        {
            std::thread::spawn(move || {
                let argv: Vec<String> = req["params"]["argv"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|v| v.as_str().map(str::to_string))
                    .collect();
                let sid = req["params"]["session"]["id"].as_str().unwrap_or("");
                let result = advisor::advise_command(&argv, sid, advisor::ADVISOR_TIMEOUT);
                println!("{}", json!({"id": req["id"], "result": result}));
                let _ = io::stdout().flush();
            });
            continue;
        }
        let result = match req["method"].as_str() {
            Some("plugin/manifest") => Ok(manifest(&parts)),
            Some("prompt/context") => {
                if std::env::var_os("GRAY_SUBAGENTS_ACTIVE").is_some() {
                    let text = std::env::var_os("GRAY_SUBAGENTS_RUN")
                        .and_then(|_| backend("context", json!({}), None, None).ok())
                        .and_then(|v| v["text"].as_str().map(str::to_owned));
                    Ok(json!({"text": text.unwrap_or_default()}))
                } else {
                    let cwd = req["params"]["cwd"].as_str().unwrap_or("");
                    let session = req["params"].get("session").cloned().unwrap_or(json!({}));
                    if let Some(sid) = session["id"].as_str().filter(|s| !s.is_empty())
                        && adoption_checked.as_deref() != Some(sid)
                        && adopt_continued_runs(sid)
                    {
                        adoption_checked = Some(sid.to_string());
                    }
                    let notices =
                        backend("context", json!({"cwd":cwd,"session":session}), None, None)
                            .ok()
                            .and_then(|v| v["text"].as_str().map(str::to_owned))
                            .unwrap_or_default();
                    let mut text = format!("{USAGE}\n{notices}");
                    let nreq = json!({"id":0,"method":"prompt/context","params":req["params"]});
                    if let (Some(r), _) = narrow::handle_narrow(&nreq)
                        && let Some(t) = r.pointer("/result/text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        text.push('\n');
                        text.push_str(t);
                    }
                    Ok(json!({"text":text}))
                }
            }
            Some("command/run") => {
                let args = req["params"]["argv"]
                    .as_array()
                    .context("command argv must be an array")?;
                let mut argv = vec!["gray-subagents".to_string()];
                argv.extend(args.iter().filter_map(|v| v.as_str().map(str::to_owned)));
                if argv.len() == 1 {
                    // Bare `/subagents` hands the terminal to this CLI's
                    // own panel (`gray subagents panel`); rows/actions
                    // ride `entries`/`view`/`stop`/`chat` in-process.
                    let text = menu()
                        .ok()
                        .and_then(|v| v["content"].as_str().map(str::to_string))
                        .unwrap_or_default();
                    Ok(json!({"terminal": ["panel", "--gray-modal"], "text": text}))
                } else {
                    let session = req["params"].get("session").cloned();
                    match Cli::try_parse_from(preprocess(argv)) {
                        // Usage/help is an answer, not a crash: the host
                        // shows `error` replies as a failed command.
                        Err(e) => Ok(json!({"text": e.render().to_string()})),
                        Ok(cli) => match cli.command {
                            // Bare `settings` in the TUI opens the host's
                            // settings pop-out; flagged stays a text set.
                            Some(Action::Settings {
                                model: None,
                                effort: None,
                                context: None,
                                max_running: None,
                            }) => Ok(json!({"terminal": ["panel", "--gray-modal"]})),
                            Some(action) => execute(action, session.as_ref())
                                .map(|v| json!({"text":present(&v)}))
                                .map_err(|e| (json!("invalid"), e.to_string())),
                            None => {
                                let text = menu()
                                    .ok()
                                    .and_then(|v| v["content"].as_str().map(str::to_string))
                                    .unwrap_or_default();
                                Ok(json!({"terminal": ["panel", "--gray-modal"], "text": text}))
                            }
                        },
                    }
                }
            }
            m => Err((
                json!(-32601),
                format!("method not found: {}", m.unwrap_or("")),
            )),
        };
        let reply = match result {
            Ok(result) => json!({"id":req["id"],"result":result}),
            Err((code, msg)) => json!({"id":req["id"],"error":{
                "code":code,"message":msg,"retryable":false,"terminal":true}}),
        };
        println!("{reply}");
        io::stdout().flush()?;
    }
    Ok(())
}
/// `/subagents NAME` and `/subagents 3` select like `open NAME`/`open 3` —
/// the menu's whole point is one-word selection. Applies to the CLI and
/// the sidecar argv alike.
fn preprocess(mut argv: Vec<String>) -> Vec<String> {
    const VERBS: &[&str] = &[
        "settings", "run", "steer", "status", "view", "stop", "widget", "manifest", "menu", "open",
        "entries", "help", "places", "set",
    ];
    if argv.len() == 2 && !argv[1].starts_with('-') && !VERBS.contains(&argv[1].as_str()) {
        argv.insert(1, "open".to_string());
    }
    argv
}

#[cfg(test)]
mod tests {
    use super::check_context;

    #[test]
    fn context_parses_like_the_python_twin() {
        for ok in [
            "auto", "AUTO", "90k", "90K", "300k", "1m", "1.5m", "90000", "0.5m",
        ] {
            assert!(check_context(ok).is_ok(), "{ok:?}");
        }
        assert_eq!(check_context(" 90K ").unwrap(), "90k");
        for bad in [
            "", " ", "ctx", "90kk", "1.5x", "0", "-5", "1e5", ".5k", "1.2.3m",
        ] {
            assert!(check_context(bad).is_err(), "{bad:?}");
        }
    }
}

#[cfg(unix)]
fn stdin_is_pipe() -> bool {
    use std::os::unix::fs::FileTypeExt;
    std::fs::metadata("/dev/fd/0")
        .map(|m| m.file_type().is_fifo() || m.file_type().is_socket())
        .unwrap_or(true)
}

#[cfg(windows)]
fn stdin_is_pipe() -> bool {
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_PIPE, GetFileType};
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};
    unsafe { GetFileType(GetStdHandle(STD_INPUT_HANDLE)) == FILE_TYPE_PIPE }
}

#[cfg(not(any(unix, windows)))]
fn stdin_is_pipe() -> bool {
    true
}

fn print_out(v: &Value) -> Result<()> {
    use std::io::IsTerminal;
    let plain = v["text"].as_str().or_else(|| v["content"].as_str());
    match plain {
        Some(text) if io::stdout().is_terminal() => println!("{}", text.trim_end()),
        _ => println!("{}", serde_json::to_string_pretty(v)?),
    }
    Ok(())
}

fn main() -> Result<()> {
    let argv: Vec<String> = std::env::args().collect();
    // Folded-in gray-narrow argv surface:
    //   `bin narrow …`  — direct narrow CLI (`gray narrow run`, lock cli_argv)
    //   `bin plan …`    — the supervisor's GRAY_NARROW_BIN self-call
    //   `bin sidecar`   — narrow-style spawn argv (sidecar_args)
    if argv.len() > 1 && argv[1] == "sidecar" {
        return sidecar();
    }
    // `gray advisor advise …` reaches a merged plugin with the part's name in
    // front.
    if argv.len() > 1 && argv[1] == "advisor" && parts().on("advisor") {
        let args = match argv[2..].split_first() {
            Some((verb, rest)) if verb == "advise" => rest.to_vec(),
            _ => argv[2..].to_vec(),
        };
        let v = advisor::advise_command(&args, "", advisor::SHELL_TIMEOUT);
        let text = v["text"].as_str().or(v["prompt"].as_str());
        println!("{}", text.unwrap_or_default());
        return Ok(());
    }
    if argv.len() > 1 && argv[1] == "panel" {
        return panel::run();
    }
    if argv.len() > 1 && (argv[1] == "narrow" || argv[1] == "plan") {
        let args = if argv[1] == "narrow" {
            argv[2..].to_vec()
        } else {
            argv[1..].to_vec()
        };
        return match narrow::narrow_cli(args) {
            Ok(s) => {
                println!("{s}");
                Ok(())
            }
            Err(e) if e == "__sidecar" => sidecar(),
            Err(e) => {
                eprintln!("{e}");
                std::process::exit(2);
            }
        };
    }
    let cli = match Cli::try_parse_from(preprocess(argv)) {
        Ok(cli) => cli,
        // `gray subagents view` from the composer runs this argv path: a
        // usage slip must print usage, not exit 2 and read as a crash.
        Err(e) => {
            print_out(&json!({"text": e.render().to_string()}))?;
            return Ok(());
        }
    };
    // Bare argv is ambiguous: the host spawns the sidecar with piped stdin,
    // while `gray subagents` from a shell or the host's cli passthrough
    // (stdin = tty or /dev/null) means "show the menu", per the README.
    let action = cli
        .command
        .or_else(|| (!stdin_is_pipe()).then_some(Action::Menu));
    if let Some(Action::Places { args }) = &action {
        let status = places(args)?.status()?;
        std::process::exit(status.code().unwrap_or(1));
    }
    if let Some(action) = action {
        print_out(&execute(action, None)?)
    } else {
        sidecar()
    }
}

#[cfg(test)]
mod manifest_tests {
    use super::*;

    /// gray headlines each tool with its declared label and only humanizes the
    /// wire name when none is set, so every folded-in tool must declare one.
    #[test]
    fn every_folded_tool_has_a_clean_label() {
        let m = manifest(&parts::Parts::with(&[]));
        let tools = m["tools"].as_array().expect("manifest tools");
        assert!(!tools.is_empty());
        for t in tools {
            let name = t["name"].as_str().unwrap_or("?");
            let label = t["label"].as_str().unwrap_or("").trim();
            assert!(!label.is_empty(), "tool {name} declares no label");
            assert!(
                !label.contains('_'),
                "tool {name} label {label:?} is a wire name"
            );
        }
    }

    /// A {field} or {a.b|filter} placeholder renders empty when the field is not
    /// a call arg, so every head path must be a declared parameter of the tool.
    #[test]
    fn every_folded_tool_preview_references_declared_params() {
        let m = manifest(&parts::Parts::with(&[]));
        for t in m["tools"].as_array().expect("manifest tools") {
            let name = t["name"].as_str().unwrap_or("?");
            let Some(preview) = t["preview"].as_str() else {
                continue;
            };
            let props = &t["parameters"]["properties"];
            let mut rest = preview;
            while let Some(open) = rest.find('{') {
                let Some(rel) = rest[open + 1..].find('}') else {
                    break;
                };
                let head = rest[open + 1..open + 1 + rel]
                    .split('|')
                    .next()
                    .unwrap_or("")
                    .split('.')
                    .next()
                    .unwrap_or("")
                    .trim();
                if !head.is_empty() {
                    assert!(
                        props.get(head).is_some(),
                        "tool {name} preview references undeclared param {head:?}"
                    );
                }
                rest = &rest[open + 1 + rel + 1..];
            }
        }
    }

    #[test]
    fn the_second_opinion_is_offered_only_while_its_part_is_on() {
        let off = manifest(&parts::Parts::with(&[]));
        assert_eq!(off["commands"], json!(["/subagents"]));
        assert_eq!(off["parts"][0]["name"], "advisor");
        assert_eq!(off["parts"][0]["default"], false);
        let on = manifest(&parts::Parts::with(&["advisor"]));
        assert_eq!(on["commands"], json!(["/subagents", "/advise"]));
        assert!(on["command_descriptions"]["/advise"].is_string());
        assert_eq!(on["tools"], off["tools"]);
    }
}
