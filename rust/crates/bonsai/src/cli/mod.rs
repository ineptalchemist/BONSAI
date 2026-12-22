//! The command-line interface: drive a bonsai store from the shell.

pub mod common;
pub mod format;
pub mod read;
pub use crate::query as resolve;
pub mod write;

use clap::{Parser, Subcommand};

use self::common::CliError;

#[derive(Parser, Debug)]
#[command(
    name = "bonsai",
    version,
    about = "Append-only, content-addressed memory"
)]
pub struct Cli {
    #[arg(long, help = "store directory holding cas/ and log.db")]
    pub root: Option<String>,
    #[arg(long, value_name = "NAME", help = "use the registered Trunk NAME")]
    pub trunk: Option<String>,
    #[arg(
        long,
        value_name = "WHO",
        help = "who is writing: human, agent, root, or system"
    )]
    pub author: Option<String>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand, Debug)]
pub enum Command {
    Init {
        /// Create the store with shared group permissions (02770/0660), even
        /// when its parent directory is not setgid.
        #[arg(long)]
        shared: bool,
    },
    Put {
        file: String,
    },
    Plant {
        name: String,
        #[arg(long)]
        path: Option<String>,
        /// Create the store with shared group permissions (02770/0660), even
        /// when its parent directory is not setgid.
        #[arg(long)]
        shared: bool,
    },
    Climb {
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Chop {
        name: String,
        #[arg(long)]
        delete: bool,
        #[arg(long)]
        force: bool,
    },
    /// Manage registry aliases for renamed Trunks: list, add/update, or remove.
    Alias {
        /// The old Trunk name (an alias key).
        name: Option<String>,
        /// The target Trunk name (omit with --remove, or for a listing).
        target: Option<String>,
        /// Remove the alias keyed by NAME.
        #[arg(long)]
        remove: bool,
    },
    Roots {
        #[arg(value_parser = ["add"])]
        action: Option<String>,
        label: Option<String>,
        path: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Arrive {
        file: String,
        #[arg(long)]
        uri: Option<String>,
        #[arg(long)]
        mime: Option<String>,
        #[arg(long, value_parser = ["source", "note", "decision", "schema"])]
        kind: Option<String>,
        #[arg(long)]
        supersedes: Option<String>,
        #[arg(long)]
        no_supersede: bool,
    },
    Rekind {
        reference: String,
        #[arg(value_parser = ["source", "note", "decision", "schema"])]
        kind: String,
    },
    Believe {
        text: String,
        #[arg(long)]
        supersedes: Option<String>,
        #[arg(long)]
        rescinds: Option<String>,
    },
    Cite {
        claim: String,
        target: String,
        #[arg(long)]
        offset: Option<i64>,
        #[arg(long)]
        length: Option<i64>,
        #[arg(long, value_parser = ["supports", "contradicts"])]
        relation: Option<String>,
        /// Cite a superseded version deliberately (requires --text).
        #[arg(long)]
        historical: bool,
        /// Why a historical cite is legitimate (recorded as the link's reasonText).
        #[arg(long)]
        text: Option<String>,
        /// Cite evidence in another registered Trunk (TARGET may be a digest or
        /// an exact source URI resolved to the current head in that Trunk).
        #[arg(long, value_name = "NAME")]
        target_trunk: Option<String>,
        /// Allow a cross-Trunk cite whose target is marked sensitive.
        #[arg(long)]
        allow_sensitive: bool,
    },
    Topic {
        id: String,
        #[arg(long)]
        name: Option<String>,
    },
    Subtopic {
        parent: String,
        child: String,
    },
    SeeAlso {
        a: String,
        b: String,
    },
    Fact {
        claim: String,
        #[arg(value_parser = ["value", "choice", "name"])]
        kind: String,
        value: String,
        #[arg(long)]
        cite: Vec<String>,
        #[arg(long)]
        reason: Option<String>,
        /// Allow a cross-Trunk cite whose target is marked sensitive.
        #[arg(long)]
        allow_sensitive: bool,
    },
    Link {
        topic: String,
        item: Option<String>,
        #[arg(long)]
        under: Vec<String>,
        #[arg(long = "except")]
        except: Vec<String>,
        #[arg(long)]
        dry_run: bool,
    },
    Unlink {
        topic: String,
        item: String,
        #[arg(long, value_parser = ["replaced", "false"])]
        reason: String,
        #[arg(long)]
        text: Option<String>,
    },
    Withdraw {
        target: String,
        #[arg(long, value_parser = ["replaced", "false"])]
        reason: String,
        #[arg(long)]
        text: Option<String>,
    },
    Mark {
        target: String,
        #[arg(long)]
        level: Option<String>,
    },
    Sync {
        directory: String,
        #[arg(long)]
        include: Vec<String>,
        #[arg(long)]
        exclude: Vec<String>,
        #[arg(long)]
        uri_prefix: Option<String>,
        #[arg(long, value_parser = ["source", "note", "decision", "schema"])]
        kind: Option<String>,
        #[arg(long, value_parser = ["source", "note", "decision", "schema"])]
        kind_all: Option<String>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        propose: bool,
        #[arg(long)]
        no_supersede: bool,
    },
    Track {
        reference: String,
        #[arg(long)]
        kind: Option<String>,
    },
    Untrack {
        uri: String,
        #[arg(long, value_parser = ["replaced", "false"])]
        reason: String,
        #[arg(long)]
        text: Option<String>,
    },
    Refresh {
        #[arg(long)]
        dry_run: bool,
    },
    Rewind {
        /// A tracked source URI whose file is an older stored version (or a
        /// forked URI): withdraw every live version except the file's.
        uri: String,
    },
    Export {
        #[arg(long)]
        out: Option<String>,
    },
    Tracked {
        #[arg(long)]
        stale: bool,
        #[arg(long)]
        deep: bool,
        #[arg(long)]
        json: bool,
    },
    Topics {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    ReviewTopics {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        all: bool,
    },
    Edges {
        topic: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Forks {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Scars {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Queue {
        #[arg(long)]
        all: bool,
        #[arg(long = "type", value_parser = ["artifact-arrived", "approval", "belief-added", "fact-added", "fact-replaced", "link", "edge", "withdraw", "rejected-claim", "sensitivity-mark", "topic-create", "policy-set"])]
        proposal_type: Option<String>,
        #[arg(long)]
        uri: Option<String>,
        #[arg(long)]
        limit: Option<i64>,
        #[arg(long)]
        ids: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Approve {
        proposal: Option<String>,
        #[arg(long)]
        uri: Option<String>,
        #[arg(long)]
        digest: Option<String>,
        #[arg(long)]
        last: bool,
        #[arg(long)]
        edit: Option<String>,
        #[arg(long)]
        mime: Option<String>,
        #[arg(long, value_parser = ["source", "note", "decision", "schema"])]
        kind: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long)]
        batch: bool,
        #[arg(long = "type", value_parser = ["artifact-arrived", "belief-added", "fact-added", "fact-replaced"])]
        ty: Option<String>,
        #[arg(long)]
        limit: Option<i64>,
        #[arg(long)]
        dry_run: bool,
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        full: bool,
        /// Allow approving a cross-Trunk proposal whose target is marked sensitive.
        #[arg(long)]
        allow_sensitive: bool,
    },
    Decline {
        proposal: String,
        #[arg(long)]
        text: Option<String>,
    },
    Review,
    View {
        reference: String,
        #[arg(long = "type", value_parser = ["artifact-arrived", "belief-added", "fact-added", "fact-replaced"])]
        ty: Option<String>,
        #[arg(long)]
        fact_kind: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Links {
        reference: String,
        #[arg(long = "type", value_parser = ["artifact-arrived", "belief-added", "fact-added", "fact-replaced"])]
        ty: Option<String>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Names {
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    Search {
        query: String,
        #[arg(long = "in", value_parser = ["belief", "artifact", "fact", "topic"])]
        only: Vec<String>,
        #[arg(long, value_parser = ["human", "agent", "co-authored", "system"])]
        origin: Vec<String>,
        #[arg(long)]
        approved: bool,
        #[arg(long)]
        unapproved: bool,
        #[arg(long, value_parser = ["source", "note", "decision", "schema"])]
        kind: Vec<String>,
        #[arg(long, default_value = "terms", value_parser = ["terms", "phrase"])]
        match_: String,
        #[arg(long)]
        any: bool,
        #[arg(long, default_value = "50")]
        limit: i64,
        #[arg(long)]
        case_sensitive: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Recall {
        query: String,
        #[arg(long)]
        all: bool,
        #[arg(long = "in", value_parser = ["belief", "artifact", "fact", "topic"])]
        only: Vec<String>,
        #[arg(long, value_parser = ["source", "note", "decision", "schema"])]
        kind: Vec<String>,
        #[arg(long, default_value = "50")]
        limit: i64,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Fold {
        #[arg(long)]
        seq: Option<u64>,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Graph {
        #[arg(long)]
        seq: Option<u64>,
        #[arg(long, default_value = "mermaid")]
        format: String,
        #[arg(long)]
        full: bool,
    },
    Log {
        #[arg(long)]
        tail: Option<i64>,
        #[arg(long)]
        full: bool,
    },
    History {
        uri: String,
        #[arg(long)]
        full: bool,
    },
    Show {
        digest: Option<String>,
        #[arg(long)]
        uri: Option<String>,
        #[arg(long)]
        out: Option<String>,
    },
    Diff {
        a: String,
        b: String,
    },
    Verify {
        /// Also verify every cited Trunk read-only (foreign links/fact cites).
        #[arg(long)]
        cross_trunk: bool,
    },
    Check {
        #[arg(long)]
        topic: Option<String>,
        #[arg(long)]
        strict: bool,
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    /// Standing groundings whose target has drifted — the re-grounding
    /// worklist, including foreign pointers and deleted-vault rows.
    StaleEvidence {
        #[arg(long)]
        json: bool,
        #[arg(long)]
        full: bool,
    },
    Policy {
        #[arg(long, value_parser = ["forbidden", "suggestions", "first-party"])]
        set: Option<String>,
        #[arg(long)]
        json: bool,
    },
}

/// Run the CLI; returns the process exit code.
pub fn run(cli: Cli) -> i32 {
    let result = dispatch(cli);
    match result {
        Ok(code) => code,
        Err(e) => {
            eprintln!("error: {e}");
            common::EXIT_USAGE
        }
    }
}

fn dispatch(cli: Cli) -> Result<i32, CliError> {
    use Command::*;
    let root = cli.root.as_deref();
    let trunk = cli.trunk.as_deref();
    let author = cli.author.as_deref();
    match cli.command {
        Verify { cross_trunk } => read::cmd_verify(root, trunk, cross_trunk),
        Fold { seq, json, full } => read::cmd_fold(root, trunk, seq, json, full),
        Graph { seq, format, full } => read::cmd_graph(root, trunk, seq, &format, full),
        Log { tail, full } => read::cmd_log(root, trunk, tail, full),
        Names { name, json } => read::cmd_names(root, trunk, name.as_deref(), json),
        Topics { json, full } => read::cmd_topics(root, trunk, json, full),
        ReviewTopics { json, all } => read::cmd_review_topics(root, trunk, json, all),
        Search {
            query,
            only,
            origin,
            approved,
            unapproved,
            kind,
            match_,
            any,
            limit,
            case_sensitive,
            json,
            full,
        } => read::cmd_search(
            root,
            trunk,
            &query,
            only,
            origin,
            approved,
            unapproved,
            kind,
            &match_,
            any,
            limit,
            case_sensitive,
            json,
            full,
        ),
        Recall {
            query,
            all,
            only,
            kind,
            limit,
            json,
            full,
        } => read::cmd_recall(root, trunk, &query, all, only, kind, limit, json, full),
        Check {
            topic,
            strict,
            json,
            full,
        } => read::cmd_check(root, trunk, topic.as_deref(), strict, json, full),
        StaleEvidence { json, full } => read::cmd_stale_evidence(root, trunk, json, full),
        Edges { topic, json, full } => read::cmd_edges(root, trunk, topic.as_deref(), json, full),
        Forks { json, full } => read::cmd_forks(root, trunk, json, full),
        Scars { json, full } => read::cmd_scars(root, trunk, json, full),
        Queue {
            all,
            proposal_type,
            uri,
            limit,
            ids,
            json,
            full,
        } => read::cmd_queue(
            root,
            trunk,
            all,
            proposal_type.as_deref(),
            uri.as_deref(),
            limit,
            ids,
            json,
            full,
        ),
        View {
            reference,
            ty,
            fact_kind,
            json,
            full,
        } => read::cmd_view(
            root,
            trunk,
            &reference,
            ty.as_deref(),
            fact_kind.as_deref(),
            json,
            full,
        ),
        Links {
            reference,
            ty,
            json,
            full,
        } => read::cmd_links(root, trunk, &reference, ty.as_deref(), json, full),
        Show { digest, uri, out } => read::cmd_show(
            root,
            trunk,
            digest.as_deref(),
            uri.as_deref(),
            out.as_deref(),
        ),
        Diff { a, b } => read::cmd_diff(root, trunk, &a, &b),
        History { uri, full } => read::cmd_history(root, trunk, &uri, full),
        Tracked { stale, deep, json } => read::cmd_tracked(root, trunk, stale, deep, json),
        Init { shared } => Ok(write::cmd_init(root, trunk, shared)),
        Put { file } => Ok(write::cmd_put(root, trunk, &file)),
        Plant { name, path, shared } => Ok(write::cmd_plant(trunk, &name, path.as_deref(), shared)),
        Climb { name, json } => Ok(write::cmd_climb(trunk, name.as_deref(), json)),
        Chop {
            name,
            delete,
            force,
        } => Ok(write::cmd_chop(trunk, &name, delete, force)),
        Alias {
            name,
            target,
            remove,
        } => Ok(write::cmd_alias(
            trunk,
            name.as_deref(),
            target.as_deref(),
            remove,
        )),
        Roots {
            action,
            label,
            path,
            json,
        } => Ok(write::cmd_roots(
            root,
            trunk,
            action.as_deref(),
            label.as_deref(),
            path.as_deref(),
            json,
        )),
        Arrive {
            file,
            uri,
            mime,
            kind,
            supersedes,
            no_supersede,
        } => Ok(write::cmd_arrive(
            root,
            trunk,
            author,
            &file,
            uri.as_deref(),
            mime.as_deref(),
            kind.as_deref(),
            supersedes.as_deref(),
            no_supersede,
        )),
        Rekind { reference, kind } => Ok(write::cmd_rekind(root, trunk, author, &reference, &kind)),
        Believe {
            text,
            supersedes,
            rescinds,
        } => Ok(write::cmd_believe(
            root,
            trunk,
            author,
            &text,
            supersedes.as_deref(),
            rescinds.as_deref(),
        )),
        Cite {
            claim,
            target,
            offset,
            length,
            relation,
            historical,
            text,
            target_trunk,
            allow_sensitive,
        } => Ok(write::cmd_cite(
            root,
            trunk,
            author,
            &claim,
            &target,
            offset,
            length,
            relation.as_deref(),
            historical,
            text.as_deref(),
            target_trunk.as_deref(),
            allow_sensitive,
        )),
        Topic { id, name } => Ok(write::cmd_topic(root, trunk, author, &id, name.as_deref())),
        Subtopic { parent, child } => Ok(write::cmd_subtopic(root, trunk, author, &parent, &child)),
        SeeAlso { a, b } => Ok(write::cmd_see_also(root, trunk, author, &a, &b)),
        Fact {
            claim,
            kind,
            value,
            cite,
            reason,
            allow_sensitive,
        } => Ok(write::cmd_fact(
            root,
            trunk,
            author,
            &claim,
            &kind,
            &value,
            cite,
            reason.as_deref(),
            allow_sensitive,
        )),
        Link {
            topic,
            item,
            under,
            except,
            dry_run,
        } => Ok(write::cmd_link(
            root,
            trunk,
            author,
            &topic,
            item.as_deref(),
            under,
            except,
            dry_run,
        )),
        Unlink {
            topic,
            item,
            reason,
            text,
        } => Ok(write::cmd_unlink(
            root,
            trunk,
            author,
            &topic,
            &item,
            &reason,
            text.as_deref(),
        )),
        Withdraw {
            target,
            reason,
            text,
        } => Ok(write::cmd_withdraw(
            root,
            trunk,
            author,
            &target,
            &reason,
            text.as_deref(),
        )),
        Mark { target, level } => Ok(write::cmd_mark(
            root,
            trunk,
            author,
            &target,
            level.as_deref(),
        )),
        Sync {
            directory,
            include,
            exclude,
            uri_prefix,
            kind,
            kind_all,
            dry_run,
            propose,
            no_supersede,
        } => Ok(write::cmd_sync(
            root,
            trunk,
            author,
            &directory,
            include,
            exclude,
            uri_prefix.as_deref(),
            kind.as_deref(),
            kind_all.as_deref(),
            dry_run,
            propose,
            no_supersede,
        )),
        Track { reference, kind } => Ok(write::cmd_track(
            root,
            trunk,
            author,
            &reference,
            kind.as_deref(),
        )),
        Untrack { uri, reason, text } => Ok(write::cmd_untrack(
            root,
            trunk,
            author,
            &uri,
            &reason,
            text.as_deref(),
        )),
        Refresh { dry_run } => Ok(write::cmd_refresh(root, trunk, author, dry_run)),
        Rewind { uri } => Ok(write::cmd_rewind(root, trunk, author, &uri)),
        Export { out } => Ok(read::cmd_export(root, trunk, out.as_deref())),
        Approve {
            proposal,
            uri,
            digest,
            last,
            edit,
            mime,
            kind,
            note,
            batch,
            ty,
            limit,
            dry_run,
            plan,
            full,
            allow_sensitive,
        } => Ok(write::cmd_approve(
            root,
            trunk,
            author,
            proposal.as_deref(),
            uri.as_deref(),
            digest.as_deref(),
            last,
            edit.as_deref(),
            mime.as_deref(),
            kind.as_deref(),
            note.as_deref(),
            batch,
            ty.as_deref(),
            limit,
            dry_run,
            plan.as_deref(),
            full,
            allow_sensitive,
        )),
        Decline { proposal, text } => Ok(write::cmd_decline(
            root,
            trunk,
            author,
            &proposal,
            text.as_deref(),
        )),
        Review => Ok(write::cmd_review(root, trunk, author)),
        Policy { set, json } => Ok(write::cmd_policy(root, trunk, author, set.as_deref(), json)),
    }
}
