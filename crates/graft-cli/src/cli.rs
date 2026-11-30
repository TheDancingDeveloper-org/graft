//! The command line (`docs/design.md` §3, §9.3): the global options and each
//! command's arguments.

use std::path::PathBuf;

use clap::parser::ValueSource;
use clap::{ArgMatches, Args, CommandFactory, Parser, Subcommand};
use clap_complete::Shell;

/// The default line when no working copy or `--at` names a snapshot.
pub(crate) const DEFAULT_LINE: &str = "main";

/// Entries per page for the paged reads, unless `--limit` says otherwise.
pub(crate) const PAGE_DEFAULT: u32 = 100;

#[derive(Debug, Parser)]
#[command(
    name = "graft",
    about = "The graft command-line client.",
    disable_version_flag = true,
    arg_required_else_help = true,
    after_help = "Server roles:\n  serve   Run the authoritative server\n  node    Run the host cache daemon\n  mirror  Import, follow, batch or export git repositories"
)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub(crate) global: Global,
    #[command(subcommand)]
    pub(crate) command: Command,
}

/// Options every command accepts.
#[derive(Clone, Debug, Args)]
pub(crate) struct Global {
    /// Print stable JSON; its schema is published with the release
    #[arg(long, global = true)]
    pub(crate) json: bool,
    /// Where to send requests: `http://host:port`, `https://…`, or `unix:/path`
    #[arg(long, global = true, value_name = "URL")]
    pub(crate) endpoint: Option<String>,
    /// Repository name (default: the working copy's)
    #[arg(long, global = true, value_name = "NAME")]
    pub(crate) repo: Option<String>,
    /// File holding the bearer token for API calls. When this is absent, `GRAFT_TOKEN` or the file named by `GRAFT_TOKEN_FILE` supplies it. A token is never taken from an argument.
    #[arg(long, global = true, value_name = "PATH")]
    pub(crate) token_file: Option<PathBuf>,
    /// Named server in the user config. Its endpoint and token file are used; the token is never an argument.
    #[arg(long, global = true, value_name = "NAME")]
    pub(crate) server: Option<String>,
    /// Run as if started in this directory, like `git -C`
    #[arg(short = 'C', long = "directory", global = true, value_name = "DIR")]
    pub(crate) directory: Option<PathBuf>,
    /// Enable commands that are not ready for general use
    #[arg(long, global = true, hide = true)]
    pub(crate) experimental: bool,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Store credentials for a named server, or list configured servers
    Login(LoginArgs),
    /// Remove a named server and its stored token
    Logout(LogoutArgs),
    /// Inspect user configuration
    Config(ConfigArgs),
    /// Check config, server, endpoint, protocol and token
    ///
    /// Exit status:
    ///
    /// * 0  every check passes
    /// * 1  any check fails or is skipped
    /// * 2  a usage error, or the working copy cannot be read, before the checks run
    Doctor,
    /// Import a git repository into a graft repository on the configured server
    Import(ImportArgs),
    /// Create a local repository and working copy
    Init(InitArgs),
    /// Open a workspace and lay out a sparse working copy
    Clone(CloneArgs),
    /// Working-copy changes against the head draft, else the base (no server needed)
    ///
    /// With --upstream it also asks the server, without moving anything,
    /// how far the line tip is ahead of the base, which files changed there,
    /// and whether the files you changed (uncommitted edits and the stack)
    /// would merge onto the tip or conflict, with the conflicting lines.
    ///
    /// With --drafts it asks which other agents' live workspaces have open
    /// drafts on the files you changed (or on PATHS), before anyone lands.
    /// That needs the repo:<r>:drafts scope.
    Status(StatusArgs),
    /// Diff the working copy, or two changesets
    Diff(DiffArgs),
    /// First-parent history
    Log(LogArgs),
    /// A changeset with its patch
    Show(ShowArgs),
    /// Line origins for a file
    Blame(BlameArgs),
    /// Print a file at a changeset
    Cat(CatArgs),
    /// List a directory at a changeset
    Ls(LsArgs),
    /// Search file contents at a changeset on the server, without a clone
    ///
    /// Works outside a working copy with --repo and --token-file. The
    /// server bounds each call; when it stops on its scan budget the output
    /// says so and --cursor resumes.
    Grep(GrepArgs),
    /// List, add or remove the slice's path prefixes
    Sparse(SparseArgs),
    /// Upload the slice's changes and create a draft on the server
    Commit(CommitArgs),
    /// Show, list, open, renew or close workspaces
    Workspace(WorkspaceArgs),
    /// Create or list lines
    Line(LineArgs),
    /// Create or list immutable tags
    Tag(TagArgs),
    /// Create repositories and manage their git mirrors and batch PRs
    Repo(RepoArgs),
    /// List, squash, reorder, split or drop the drafts between the base and the head
    Stack(StackArgs),
    /// Move the base to the line tip (the server rebases a stack; conflicts are written into the files)
    Sync,
    /// Land the stack on the line
    Land(LandArgs),
    /// Add a draft that inverts a changeset
    Revert(RevertArgs),
    /// Add a draft that re-applies a landed changeset (a cherry-pick; conflicts are written into the files)
    Pick(PickArgs),
    /// Record a check result for a changeset (for CI)
    #[command(hide = true)]
    Attest(AttestArgs),
    /// List attestations for a changeset or line range
    #[command(hide = true)]
    Attestations(AttestationsArgs),
    /// Show check state for landings on a line
    #[command(hide = true)]
    Checks(ChecksArgs),
    /// List landings waiting for review
    #[command(hide = true)]
    ReviewQueue(ReviewQueueArgs),
    /// CI helpers: exchange the job's identity token for a graft token
    #[command(hide = true)]
    Ci(CiArgs),
    /// Call a read operation of the API, with JSON in and out
    Api(ApiArgs),
    /// Print versions
    Version,
    /// Run the MCP server over stdio, for agents
    ///
    /// Serves graft's MCP tools against the remote API, at the endpoint the
    /// other commands use. Inside a working copy it adds the working-copy
    /// tools: graft_status, graft_commit with from_working_copy, and
    /// graft_land and graft_sync that move the working copy. Standard output
    /// is the MCP channel; messages go to standard error. The token comes
    /// from the working copy's named server, `--server`, `--token-file`, or
    /// `GRAFT_TOKEN`, and is never printed.
    Mcp(McpArgs),
    /// Run the LSP server over stdio
    Lsp {
        /// Arguments passed to the LSP server
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        args: Vec<String>,
    },
    /// Print a shell completion script
    Completions {
        /// Shell to generate completions for
        #[arg(value_enum)]
        shell: Shell,
    },
    /// Generate manual pages
    #[command(hide = true)]
    Man {
        /// Directory to write manual pages into
        #[arg(long, value_name = "DIR")]
        out: PathBuf,
    },
    /// Run the authoritative server
    #[command(hide = true)]
    Serve(ServeArgs),
    /// Run the host cache daemon
    #[command(hide = true)]
    Node(RoleArgs),
    /// Import, follow, batch or export git repositories
    Mirror(RoleArgs),
    /// Commands designed but not built yet
    #[command(external_subcommand)]
    Planned(Vec<String>),
}

/// The public command tree used by generated documentation and completions.
pub(crate) fn public_command() -> clap::Command {
    let command = Cli::command();
    clap::Command::new("graft")
        .about("The graft command-line client.")
        .disable_version_flag(true)
        .arg_required_else_help(true)
        .args(
            command
                .get_arguments()
                .filter(|argument| !argument.is_hide_set())
                .cloned(),
        )
        .subcommands(
            command
                .get_subcommands()
                .filter(|subcommand| !subcommand.is_hide_set())
                .cloned(),
        )
}

/// Which MCP client a registration snippet is for.
#[derive(Clone, Copy, Debug, clap::ValueEnum)]
pub(crate) enum McpClient {
    /// `claude mcp add`
    Claude,
    /// A Codex `config.toml` block
    Codex,
    /// A Cursor `.cursor/mcp.json` block
    Cursor,
}

#[derive(Debug, Args)]
pub(crate) struct McpArgs {
    /// Print the registration snippet for this client and exit. Never prints a token.
    #[arg(long, value_enum, value_name = "CLIENT")]
    pub(crate) print_config: Option<McpClient>,
}

/// `graft import <path-or-url>`.
#[derive(Debug, Args)]
pub(crate) struct ImportArgs {
    /// A local git directory, or a `file://`, `https://`, `ssh://` or `git@` URL
    pub(crate) source: PathBuf,
    /// Graft repository to create or update
    #[arg(long, value_name = "NAME")]
    pub(crate) repo: String,
    /// Graft line the default git branch lands on
    #[arg(long, value_name = "NAME", default_value = "main")]
    pub(crate) line: String,
    /// Mirror database file. A URL import needs one; a path defaults to `<source>/graft-mirror.sqlite`
    #[arg(long, value_name = "FILE")]
    pub(crate) db: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub(crate) struct ServeArgs {
    /// Zero-config loopback server: generated key, admin token in the user config
    #[arg(long)]
    pub(crate) dev: bool,
    /// Data directory (objects and metadata). Dev default: `./.graft-serve`
    #[arg(long, value_name = "DIR")]
    pub(crate) data: Option<std::path::PathBuf>,
    /// State directory for the signing key. Dev default: `./.graft-serve-state`
    #[arg(long, value_name = "DIR")]
    pub(crate) state: Option<std::path::PathBuf>,
    /// Repository to create. Dev default: `dev`
    #[arg(long, value_name = "NAME")]
    pub(crate) repo: Option<String>,
    /// Listen address. Dev default: `127.0.0.1:0`
    #[arg(long, value_name = "ADDR")]
    pub(crate) listen: Option<String>,
    /// Allow a non-loopback listen address in dev mode
    #[arg(long)]
    pub(crate) insecure_bind: bool,
    /// Named server written into the user config. Dev default: the repository name
    #[arg(long, value_name = "NAME")]
    pub(crate) server: Option<String>,
    /// Arguments passed to the production server role
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub(crate) args: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct RoleArgs {
    /// Arguments passed to the role
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub(crate) args: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct LoginArgs {
    /// Server name to store
    pub(crate) name: Option<String>,
    /// List configured servers without changing them
    #[arg(long, conflicts_with = "name")]
    pub(crate) list: bool,
}

#[derive(Debug, Args)]
pub(crate) struct LogoutArgs {
    /// Server name to remove
    pub(crate) name: String,
}

#[derive(Debug, Args)]
pub(crate) struct ConfigArgs {
    #[command(subcommand)]
    pub(crate) command: ConfigCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigCommand {
    /// Print named servers and the effective selection; tokens are redacted
    Show,
}

/// Whether `clone --line` was written on the command line. Clap's
/// `ValueSource` covers `--line b` and `--line=b`; a default value does not
/// count.
pub(crate) fn clone_line_from_command_line(matches: &ArgMatches) -> bool {
    matches
        .subcommand_matches("clone")
        .and_then(|clone| clone.value_source("line"))
        == Some(ValueSource::CommandLine)
}

#[derive(Debug, Args)]
pub(crate) struct CloneArgs {
    /// Repository to clone
    pub(crate) repo: String,
    /// Directory to create (default: the repository name's last segment)
    pub(crate) dir: Option<PathBuf>,
    /// Line whose tip to clone, unless `--at` is given
    #[arg(long, default_value = DEFAULT_LINE)]
    pub(crate) line: String,
    /// True when `--line` was passed, in either `--line b` or `--line=b`
    /// form. The default does not count, so a URL `?line=` is not reported
    /// as a conflict with the implicit `main`.
    #[arg(skip)]
    pub(crate) line_explicit: bool,
    /// Snapshot to clone: a changeset id or a ref name
    #[arg(long, value_name = "REV")]
    pub(crate) at: Option<String>,
    /// Include only this path prefix (repeatable; default: the whole snapshot)
    #[arg(long = "path", value_name = "PREFIX")]
    pub(crate) paths: Vec<String>,
    /// With `--path`, also include the files at the repository root
    #[arg(long)]
    pub(crate) root_files: bool,
}

#[derive(Debug, Args)]
pub(crate) struct InitArgs {
    /// Directory to create (default: the current directory)
    #[arg(value_name = "DIR")]
    pub(crate) dir: Option<PathBuf>,
    /// Repository name (default: the directory name)
    #[arg(long, value_name = "NAME")]
    pub(crate) repo: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct StatusArgs {
    /// Also compare with the line tip (read-only; contacts the server)
    #[arg(long)]
    pub(crate) upstream: bool,
    /// With --upstream: the most entries in each list
    #[arg(long, default_value_t = PAGE_DEFAULT, requires = "upstream")]
    pub(crate) limit: u32,
    /// With --upstream: resume token for the line's changed files
    #[arg(long, value_name = "TOKEN", requires = "upstream")]
    pub(crate) cursor: Option<String>,
    /// Also list other live workspaces with open drafts on your changed
    /// files (read-only; contacts the server)
    #[arg(long)]
    pub(crate) drafts: bool,
    /// Also list the untracked entries that `.gitignore` and
    /// `.graftignore` ignore (an ignored directory is one entry)
    #[arg(long)]
    pub(crate) ignored: bool,
    /// With --drafts: ask about these files or directories instead
    #[arg(value_name = "PATHS", requires = "drafts")]
    pub(crate) paths: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct DiffArgs {
    /// The earlier changeset or ref
    pub(crate) from: Option<String>,
    /// The later changeset or ref. With neither, diff the working copy.
    pub(crate) to: Option<String>,
    /// Restrict to this path or directory (repeatable)
    #[arg(long = "path", value_name = "PATH")]
    pub(crate) paths: Vec<String>,
    /// Paths after `--`, the same as repeating --path
    #[arg(last = true, value_name = "PATHS")]
    pub(crate) trailing_paths: Vec<String>,
    /// Files per page
    #[arg(long, default_value_t = PAGE_DEFAULT)]
    pub(crate) limit: u32,
    /// Resume token from a previous page
    #[arg(long, value_name = "TOKEN")]
    pub(crate) cursor: Option<String>,
    /// Per-file added and removed line counts, and a summary
    #[arg(long)]
    pub(crate) stat: bool,
    /// Print only the changed paths
    #[arg(long, conflicts_with = "stat")]
    pub(crate) name_only: bool,
}

#[derive(Debug, Args)]
pub(crate) struct LogArgs {
    /// Start here: a changeset id or ref (default: the working copy's base, else `main`)
    #[arg(long, value_name = "REV")]
    pub(crate) at: Option<String>,
    /// Only changesets that touch this path or directory (repeatable)
    #[arg(long = "path", value_name = "PATH")]
    pub(crate) paths: Vec<String>,
    /// Changesets per page
    #[arg(short = 'n', long, default_value_t = 50)]
    pub(crate) limit: u32,
    /// Resume token from a previous page
    #[arg(long, value_name = "TOKEN")]
    pub(crate) cursor: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct ShowArgs {
    /// The changeset id or ref
    pub(crate) rev: String,
    /// Patch files per page
    #[arg(long, default_value_t = PAGE_DEFAULT)]
    pub(crate) limit: u32,
    /// Resume token from a previous page of files
    #[arg(long, value_name = "TOKEN")]
    pub(crate) cursor: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct BlameArgs {
    /// The file
    pub(crate) path: String,
    /// The snapshot (default: the working copy's base, else `main`)
    #[arg(long, value_name = "REV")]
    pub(crate) at: Option<String>,
    /// Only lines `START:END` (0-based, END exclusive)
    #[arg(long, value_name = "START:END")]
    pub(crate) lines: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct CatArgs {
    /// The file
    pub(crate) path: String,
    /// The snapshot (default: the working copy's base, else `main`)
    #[arg(long, value_name = "REV")]
    pub(crate) at: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct LsArgs {
    /// The directory (default: the root)
    pub(crate) path: Option<String>,
    /// The snapshot (default: the working copy's base, else `main`)
    #[arg(long, value_name = "REV")]
    pub(crate) at: Option<String>,
    /// List every descendant, not only the direct children
    #[arg(long, short = 'R')]
    pub(crate) recursive: bool,
    /// Entries per page
    #[arg(long, default_value_t = PAGE_DEFAULT)]
    pub(crate) limit: u32,
    /// Resume token from a previous page
    #[arg(long, value_name = "TOKEN")]
    pub(crate) cursor: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct GrepArgs {
    /// The pattern: a literal unless --regex (-E) is given
    pub(crate) pattern: String,
    /// The snapshot (default: the working copy's base, else `main`)
    #[arg(long, value_name = "REV")]
    pub(crate) at: Option<String>,
    /// Only under this path prefix (repeatable)
    #[arg(long = "path", value_name = "PREFIX")]
    pub(crate) paths: Vec<String>,
    /// Only files whose name matches this glob, e.g. `*.rs`; a glob with
    /// `/` matches the full path (repeatable)
    #[arg(long = "glob", short = 'g', value_name = "GLOB")]
    pub(crate) globs: Vec<String>,
    /// Treat the pattern as a regular expression (Rust regex syntax)
    #[arg(long, short = 'E')]
    pub(crate) regex: bool,
    /// Match case-insensitively
    #[arg(long, short = 'i')]
    pub(crate) ignore_case: bool,
    /// Lines of context around each match (at most 10)
    #[arg(long, value_name = "N", default_value_t = 0)]
    pub(crate) context: u32,
    /// Matches per page
    #[arg(long, default_value_t = PAGE_DEFAULT)]
    pub(crate) limit: u32,
    /// Resume token from a previous page
    #[arg(long, value_name = "TOKEN")]
    pub(crate) cursor: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct SparseArgs {
    /// What to do (default: list)
    #[command(subcommand)]
    pub(crate) action: Option<SparseAction>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum SparseAction {
    /// List the prefixes the working copy holds
    List,
    /// Add prefixes and fetch them
    Add {
        /// Path prefixes to add
        #[arg(required = true)]
        prefixes: Vec<String>,
    },
    /// Remove prefixes; their files stay on disk, untouched
    Remove {
        /// Path prefixes to remove
        #[arg(required = true)]
        prefixes: Vec<String>,
    },
}

#[derive(Debug, Args)]
pub(crate) struct CommitArgs {
    /// The message (required, unless --amend keeps the old one)
    #[arg(short, long, value_name = "MESSAGE")]
    pub(crate) message: Option<String>,
    /// Replace the head draft instead of adding one; the old head is superseded
    #[arg(long)]
    pub(crate) amend: bool,
    /// The author as `Name <email>` (default: GRAFT_AUTHOR_NAME and GRAFT_AUTHOR_EMAIL, else $USER with no email)
    #[arg(long, value_name = "AUTHOR")]
    pub(crate) author: Option<String>,
    /// What kind of author this is: human, agent, bot or ci (default: GRAFT_AUTHOR_KIND, else human)
    #[arg(long, value_name = "KIND")]
    pub(crate) author_kind: Option<String>,
    /// Metadata `KEY=VALUE` for tools (repeatable)
    #[arg(long = "meta", value_name = "KEY=VALUE")]
    pub(crate) meta: Vec<String>,
}

#[derive(Debug, Args)]
pub(crate) struct WorkspaceArgs {
    /// What to do (default: show)
    #[command(subcommand)]
    pub(crate) action: Option<WorkspaceAction>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum WorkspaceAction {
    /// Show a workspace (default: the working copy's)
    Show {
        /// The workspace
        name: Option<String>,
    },
    /// List your workspaces
    List {
        /// Workspaces per page
        #[arg(long, default_value_t = PAGE_DEFAULT)]
        limit: u32,
        /// Resume token from a previous page
        #[arg(long, value_name = "TOKEN")]
        cursor: Option<String>,
    },
    /// Open a workspace: for the working copy at its base, or on a line's tip
    Open {
        /// The name (default: one the server picks)
        name: Option<String>,
        /// Outside a working copy, the line to track
        #[arg(long, default_value = DEFAULT_LINE)]
        line: String,
    },
    /// Renew a workspace's lease
    Renew {
        /// The workspace (default: the working copy's)
        name: Option<String>,
        /// Lease length in seconds (default: 2 hours)
        #[arg(long, value_name = "SECONDS")]
        lease: Option<u64>,
    },
    /// Close a workspace; its drafts become abandoned
    Close {
        /// The workspace (default: the working copy's)
        name: Option<String>,
        /// Ask the server to keep the drafts
        #[arg(long)]
        keep_drafts: bool,
    },
}

#[derive(Debug, Args)]
pub(crate) struct LineArgs {
    /// What to do
    #[command(subcommand)]
    pub(crate) action: LineAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum LineAction {
    /// Fork a new line at a changeset; an existing line is never overwritten
    Create {
        /// The new line's name
        name: String,
        /// Where it starts: a changeset id or ref
        #[arg(long, value_name = "REV")]
        from: String,
    },
    /// Merge another line into a line; only the target moves
    Merge {
        /// The source line, only read
        src: String,
        /// The target line (default: the working copy's line)
        #[arg(long, value_name = "LINE")]
        into: Option<String>,
        /// The source changeset to merge: an id or ref on the source line (default: its tip)
        #[arg(long, value_name = "REV")]
        at: Option<String>,
        /// Message of the merge landing
        #[arg(short, long, value_name = "MSG")]
        message: Option<String>,
        /// How a file both sides changed is merged: `line` or `file`
        #[arg(long, value_enum, value_name = "MODE", default_value_t = LandMerge::Line)]
        merge: LandMerge,
        /// On a conflict, sync this working copy (on the target line) to the tip and write the merge into the files
        #[arg(long)]
        sync: bool,
    },
    /// List a line's merge points, newest first
    Merges {
        /// The target line (default: the working copy's line)
        dst: Option<String>,
        /// Only merges from this line
        #[arg(long, value_name = "LINE")]
        from: Option<String>,
        /// Merge points per page
        #[arg(long, default_value_t = PAGE_DEFAULT)]
        limit: u32,
        /// Resume token from a previous page
        #[arg(long, value_name = "TOKEN")]
        cursor: Option<String>,
    },
    /// List the lines, in name order
    List {
        /// Only lines whose name starts with this
        #[arg(long, value_name = "PREFIX")]
        prefix: Option<String>,
        /// Lines per page
        #[arg(long, default_value_t = PAGE_DEFAULT)]
        limit: u32,
        /// Resume token from a previous page
        #[arg(long, value_name = "TOKEN")]
        cursor: Option<String>,
    },
}

#[derive(Debug, Args)]
pub(crate) struct RepoArgs {
    /// What to do
    #[command(subcommand)]
    pub(crate) action: RepoAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum RepoAction {
    /// Create a repository; needs repos:admin (the creator then administers it) or the repository's admin
    Create {
        /// The repository's name, or a graft URL naming it
        name: String,
    },
    /// Bind, change, credential, remove, purge or show a repository's git mirrors
    Mirror {
        /// What to do
        #[command(subcommand)]
        action: MirrorAction,
    },
    /// Cut, show or list the batch PRs of a line
    Batch {
        /// What to do
        #[command(subcommand)]
        action: BatchAction,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum MirrorAction {
    /// Bind a repository to an upstream; needs mirror:bind (the server operator or an oversight-kind token), and mirror:export for export lines
    Add {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The upstream URL (https:// or ssh://), on the server's allowlist
        upstream: String,
        /// Follow an upstream branch into a line, as BRANCH=LINE; repeatable
        #[arg(long, value_name = "BRANCH=LINE")]
        follow: Vec<String>,
        /// Export a line to an upstream branch, as BRANCH=LINE; repeatable
        #[arg(long, value_name = "BRANCH=LINE")]
        export: Vec<String>,
        /// Poll interval in seconds (default: the server's)
        #[arg(long, value_name = "SECONDS")]
        interval: Option<u32>,
        /// Add the mirror disabled
        #[arg(long)]
        disabled: bool,
        /// Import start point (a 40-hex commit sha): it imports as a root and history before it is never walked; set once
        #[arg(long, value_name = "SHA")]
        start_at: Option<String>,
    },
    /// Enable, disable or change a mirror; needs the repository's admin (mirror:export to change export lines)
    Set {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The mirror's upstream URL
        upstream: String,
        /// Enable the mirror
        #[arg(long, conflicts_with = "disable")]
        enable: bool,
        /// Disable the mirror
        #[arg(long)]
        disable: bool,
        /// Replace the lines: follow BRANCH=LINE; repeatable
        #[arg(long, value_name = "BRANCH=LINE")]
        follow: Vec<String>,
        /// Replace the lines: export BRANCH=LINE; repeatable
        #[arg(long, value_name = "BRANCH=LINE")]
        export: Vec<String>,
        /// Poll interval in seconds
        #[arg(long, value_name = "SECONDS")]
        interval: Option<u32>,
        /// Import start point (a 40-hex commit sha): it imports as a root and history before it is never walked; set once
        #[arg(long, value_name = "SHA")]
        start_at: Option<String>,
    },
    /// Seal a credential into a mirror; needs mirror:bind and read access. Read from a file or standard input, never an argument
    Credential {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The mirror's upstream URL
        upstream: String,
        /// File holding the credential
        #[arg(
            long,
            value_name = "PATH",
            required_unless_present = "stdin",
            conflicts_with = "stdin"
        )]
        from_file: Option<PathBuf>,
        /// Read the credential from standard input
        #[arg(long)]
        stdin: bool,
    },
    /// Remove a mirror; its lines stay closed to lands unless --clear-followed. Needs mirror:bind
    Remove {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The mirror's upstream URL
        upstream: String,
        /// Also clear the followed-line markers, opening the lines to lands
        #[arg(long)]
        clear_followed: bool,
    },
    /// Request deletion of a removed or disabled mirror's local data; needs mirror:bind
    Purge {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The mirror's upstream URL
        upstream: String,
        /// Idempotency key: pass the one a failed attempt printed to retry it
        #[arg(long, value_name = "ID")]
        request_id: Option<String>,
    },
    /// Create a followed-line marker after repairing a mirror; needs repository admin
    MarkFollowed {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The line followed from the upstream
        #[arg(long, value_name = "LINE")]
        line: String,
        /// The last imported changeset (defaults to the mirror status when available)
        #[arg(long, value_name = "ID")]
        changeset: Option<String>,
        /// Replace an existing marker; the value is its expected old target
        #[arg(long, value_name = "ID")]
        force: Option<String>,
    },
    /// Show mirrors and their poll status; never a credential
    Status {
        /// One repository (default: every repository you can read)
        #[arg(value_name = "REPO")]
        name: Option<String>,
        /// Only this upstream of the repository
        #[arg(long, value_name = "URL", requires = "name")]
        upstream: Option<String>,
        /// Most mirrors to show
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
        /// Resume token from a previous page
        #[arg(long, value_name = "TOKEN")]
        cursor: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum BatchAction {
    /// Request a batch PR of a line's lands; needs the repository's admin or mirror:export (an oversight-kind token). A retry with the same --request-id returns the same request
    Cut {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The line to batch
        #[arg(long, default_value = "main")]
        line: String,
        /// Full id of the changeset the batch starts after; leave it unset - the mirror service cuts at the base line's tip and refuses a chosen base
        #[arg(long, value_name = "CHANGESET")]
        base: Option<String>,
        /// Full id of a changeset to leave out; repeatable
        #[arg(long, value_name = "CHANGESET")]
        exclude: Vec<String>,
        /// Idempotency key: pass the one a failed attempt printed to retry it
        #[arg(long, value_name = "ID")]
        request_id: Option<String>,
    },
    /// Show a line's open batch
    Status {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The line
        #[arg(long, default_value = "main")]
        line: String,
    },
    /// Cancel a stuck batch or other mirror request and free its line; needs mirror:bind (the server operator or an oversight-kind token)
    Cancel {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// The request's id, as `batch status` or `batch list` show it
        #[arg(value_name = "ID")]
        id: u64,
    },
    /// List a repository's batches
    List {
        /// The graft repository
        #[arg(value_name = "REPO")]
        name: String,
        /// Only this line's batches
        #[arg(long)]
        line: Option<String>,
        /// Most batches to show
        #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(u32).range(1..=100))]
        limit: u32,
        /// Resume token from a previous page
        #[arg(long, value_name = "TOKEN")]
        cursor: Option<String>,
    },
}

#[derive(Debug, Args)]
pub(crate) struct TagArgs {
    /// What to do
    #[command(subcommand)]
    pub(crate) action: TagAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum TagAction {
    /// Tag a changeset as `tags/<name>`; a tag never moves and is never re-created
    Create {
        /// The tag's name (`tags/` is added when missing)
        name: String,
        /// What to tag: a changeset id or ref
        #[arg(long, value_name = "REV", default_value = DEFAULT_LINE)]
        at: String,
    },
    /// List the tags, in name order
    List {
        /// Only tags whose name (after `tags/`) starts with this
        #[arg(long, value_name = "PREFIX")]
        prefix: Option<String>,
        /// Refs per page
        #[arg(long, default_value_t = PAGE_DEFAULT)]
        limit: u32,
        /// Resume token from a previous page
        #[arg(long, value_name = "TOKEN")]
        cursor: Option<String>,
    },
}

#[derive(Debug, Args)]
pub(crate) struct StackArgs {
    /// What to do (default: list)
    #[command(subcommand)]
    pub(crate) action: Option<StackAction>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum StackAction {
    /// List the drafts, oldest first
    List,
    /// Squash adjacent drafts into one (default: the whole stack)
    Squash {
        /// The drafts, by id or unique id prefix
        drafts: Vec<String>,
    },
    /// Put the drafts in a new order, oldest first
    Reorder {
        /// Every draft, by id or unique id prefix, oldest first
        #[arg(required = true)]
        drafts: Vec<String>,
    },
    /// Split a draft into one draft per part; paths no part names stay in a last draft
    Split {
        /// The draft, by id or unique id prefix
        draft: String,
        /// The paths (or directories) of one part, comma-separated (repeatable)
        #[arg(long = "part", value_name = "PATHS", required = true)]
        parts: Vec<String>,
    },
    /// Drop a draft from the stack
    Drop {
        /// The draft, by id or unique id prefix
        draft: String,
    },
}

#[derive(Debug, Args)]
pub(crate) struct LandArgs {
    /// Wait up to this many seconds for a contended land (default: 60)
    #[arg(long, value_name = "SECONDS")]
    pub(crate) wait: Option<u64>,
    /// Land the stack as one changeset
    #[arg(long)]
    pub(crate) squash: bool,
    /// On a conflict, sync to the tip and write the conflicts into the files (still exits 3)
    #[arg(long)]
    pub(crate) sync: bool,
    /// How the server's rebase treats a file both sides changed: `line` merges text files line by line, `file` refuses any file changed on both sides
    #[arg(long, value_enum, value_name = "MODE", default_value_t = LandMerge::Line)]
    pub(crate) merge: LandMerge,
    /// Skip the pre-land check (the dry-run rebase that stops a land on a real conflict, and the draft-overlap report)
    #[arg(long)]
    pub(crate) no_check: bool,
    /// Land a merge resolution: record a merge point from `<line>@<rev>`
    #[arg(long, value_name = "LINE@REV")]
    pub(crate) merged_from: Option<String>,
}

/// How `graft land` merges a file both sides changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum LandMerge {
    /// Three-way line merge for text files under 1 MiB
    Line,
    /// Any file changed on both sides conflicts
    File,
}

#[derive(Debug, Args)]
pub(crate) struct RevertArgs {
    /// The changeset to invert: an id or a ref
    pub(crate) rev: String,
    /// Land the inverse on this line in the same call, instead of adding a draft.
    /// The server builds and lands it; the token needs `land:<line>` on this
    /// repository by name (a wildcard repository scope does not do), not `write`.
    /// The change must already be on the line. Fails if the server did not land it
    #[arg(long, value_name = "LINE")]
    pub(crate) land: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct PickArgs {
    /// The landed changeset to re-apply: an id or a ref
    pub(crate) rev: String,
    /// How a file both sides changed is merged
    #[arg(long, value_enum, value_name = "MODE", default_value_t = LandMerge::Line)]
    pub(crate) merge: LandMerge,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum AttestKindArg {
    Check,
    Review,
    Approval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum AttestStatusArg {
    Pass,
    Fail,
    Pending,
    Error,
}

#[derive(Debug, Args)]
pub(crate) struct AttestArgs {
    /// The changeset attested: an id or a ref
    pub(crate) rev: String,
    /// What the attestation records
    #[arg(long, value_enum, requires = "status", requires = "name")]
    pub(crate) kind: Option<AttestKindArg>,
    /// The attestation outcome
    #[arg(long, value_enum, requires = "kind", requires = "name")]
    pub(crate) status: Option<AttestStatusArg>,
    /// The check or review name
    #[arg(long, value_name = "NAME", requires = "kind", requires = "status")]
    pub(crate) name: Option<String>,
    /// Legacy check name
    #[arg(long, value_name = "NAME")]
    pub(crate) check: Option<String>,
    /// The legacy check passed
    #[arg(long, conflicts_with = "fail")]
    pub(crate) pass: bool,
    /// The legacy check failed
    #[arg(long, conflicts_with = "pass")]
    pub(crate) fail: bool,
    /// A link to the run or review
    #[arg(long, value_name = "URL", default_value = "")]
    pub(crate) url: String,
}

#[derive(Debug, Args)]
pub(crate) struct AttestationsArgs {
    /// One changeset: an id or a ref
    pub(crate) rev: Option<String>,
    /// Read attestations for positions on this line
    #[arg(long, value_name = "LINE")]
    pub(crate) line: Option<String>,
    /// First line position
    #[arg(long, value_name = "POS", requires = "line")]
    pub(crate) from: Option<u64>,
    /// Last line position
    #[arg(long, value_name = "POS", requires = "line")]
    pub(crate) to: Option<u64>,
}

#[derive(Debug, Args)]
pub(crate) struct ChecksArgs {
    /// The line whose landings to inspect
    pub(crate) line: String,
    /// First line position
    #[arg(long, value_name = "POS", default_value_t = 0)]
    pub(crate) from: u64,
}

#[derive(Debug, Args)]
pub(crate) struct ReviewQueueArgs {
    /// The line whose landings need review
    pub(crate) line: String,
    /// Only landings after this journal position
    #[arg(long, value_name = "LSN", default_value_t = 0)]
    pub(crate) since: u64,
    /// Only landings touching this path or directory
    #[arg(long, value_name = "PATH")]
    pub(crate) path: Option<String>,
    /// Only landings changing at most this many lines
    #[arg(long, value_name = "N")]
    pub(crate) max_lines: Option<u32>,
    /// Maximum landings to return
    #[arg(long, value_name = "N", default_value_t = PAGE_DEFAULT)]
    pub(crate) limit: u32,
}

#[derive(Debug, Args)]
pub(crate) struct CiArgs {
    #[command(subcommand)]
    pub(crate) action: CiAction,
}

#[derive(Debug, Subcommand)]
pub(crate) enum CiAction {
    /// Exchange the CI job's identity token (on standard input) for a short graft token, written to --out
    Exchange(CiExchangeArgs),
}

/// The CI system a job runs on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum CiProvider {
    /// GitHub Actions OIDC
    Github,
    /// A Woodpecker job token
    Woodpecker,
}

impl CiProvider {
    /// The name on the command line.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Github => "github",
            Self::Woodpecker => "woodpecker",
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct CiExchangeArgs {
    /// The CI system
    #[arg(long, value_enum)]
    pub(crate) provider: CiProvider,
    /// Pin the token to the changeset the job attests (a binding that can attest requires it)
    #[arg(long, value_name = "ID")]
    pub(crate) changeset: Option<String>,
    /// File to write the graft token to (mode 0600; replaced whole). The token is never printed.
    #[arg(long, value_name = "PATH")]
    pub(crate) out: PathBuf,
}

#[derive(Debug, Args)]
pub(crate) struct ApiArgs {
    /// The operation, as named by `--list` (for example `list_tree`)
    pub(crate) op: Option<String>,
    /// List every operation and how the CLI surfaces it
    #[arg(long, conflicts_with = "op")]
    pub(crate) list: bool,
    /// JSON request from a file, or `-` for standard input (default: standard input, when it is not a terminal)
    #[arg(long, value_name = "FILE")]
    pub(crate) input: Option<PathBuf>,
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn command_tree_is_valid() {
        Cli::command().debug_assert();
    }
}
