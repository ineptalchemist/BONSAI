//! Writes and store administration (ported next increment).

use super::common::EXIT_INTERNAL;

fn stub(name: &str) -> i32 {
    eprintln!("error: `{name}` is not implemented in the Rust port yet");
    EXIT_INTERNAL
}

#[allow(clippy::too_many_arguments)]
pub fn cmd_arrive(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _file: &str, _uri: Option<&str>, _mime: Option<&str>, _kind: Option<&str>, _supersedes: Option<&str>, _no_supersede: bool) -> i32 { stub("arrive") }
pub fn cmd_init(_root: Option<&str>, _trunk: Option<&str>) -> i32 { stub("init") }
pub fn cmd_put(_root: Option<&str>, _trunk: Option<&str>, _file: &str) -> i32 { stub("put") }
pub fn cmd_plant(_name: &str, _path: Option<&str>) -> i32 { stub("plant") }
pub fn cmd_climb(_name: Option<&str>, _json: bool) -> i32 { stub("climb") }
pub fn cmd_chop(_name: &str, _delete: bool, _force: bool) -> i32 { stub("chop") }
pub fn cmd_roots(_action: Option<&str>, _label: Option<&str>, _path: Option<&str>, _json: bool) -> i32 { stub("roots") }
pub fn cmd_rekind(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _reference: &str, _kind: &str) -> i32 { stub("rekind") }
pub fn cmd_believe(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _text: &str, _supersedes: Option<&str>, _rescinds: Option<&str>) -> i32 { stub("believe") }
pub fn cmd_cite(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _claim: &str, _target: &str, _offset: Option<i64>, _length: Option<i64>, _relation: Option<&str>) -> i32 { stub("cite") }
pub fn cmd_topic(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _id: &str, _name: Option<&str>) -> i32 { stub("topic") }
pub fn cmd_subtopic(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _parent: &str, _child: &str) -> i32 { stub("subtopic") }
pub fn cmd_see_also(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _a: &str, _b: &str) -> i32 { stub("see-also") }
pub fn cmd_fact(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _claim: &str, _kind: &str, _value: &str, _cite: Vec<String>, _reason: Option<&str>) -> i32 { stub("fact") }
pub fn cmd_link(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _topic: &str, _item: Option<&str>, _under: Vec<String>, _except: Vec<String>, _dry_run: bool) -> i32 { stub("link") }
pub fn cmd_unlink(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _topic: &str, _item: &str, _reason: &str, _text: Option<&str>) -> i32 { stub("unlink") }
pub fn cmd_withdraw(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _target: &str, _reason: &str, _text: Option<&str>) -> i32 { stub("withdraw") }
pub fn cmd_mark(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _target: &str, _level: Option<&str>) -> i32 { stub("mark") }
#[allow(clippy::too_many_arguments)]
pub fn cmd_sync(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _directory: &str, _include: Vec<String>, _exclude: Vec<String>, _uri_prefix: Option<&str>, _kind: Option<&str>, _kind_all: Option<&str>, _dry_run: bool, _propose: bool, _no_supersede: bool) -> i32 { stub("sync") }
pub fn cmd_track(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _reference: &str, _kind: Option<&str>) -> i32 { stub("track") }
pub fn cmd_untrack(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _uri: &str, _reason: &str, _text: Option<&str>) -> i32 { stub("untrack") }
pub fn cmd_refresh(_root: Option<&str>, _trunk: Option<&str>, _dry_run: bool) -> i32 { stub("refresh") }
#[allow(clippy::too_many_arguments)]
pub fn cmd_approve(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _proposal: Option<&str>, _uri: Option<&str>, _digest: Option<&str>, _last: bool, _edit: Option<&str>, _mime: Option<&str>, _kind: Option<&str>, _note: Option<&str>, _batch: bool, _ty: Option<&str>, _limit: Option<i64>, _dry_run: bool, _plan: Option<&str>, _full: bool) -> i32 { stub("approve") }
pub fn cmd_policy(_root: Option<&str>, _trunk: Option<&str>, _author: Option<&str>, _set: Option<&str>, _json: bool) -> i32 { stub("policy") }
