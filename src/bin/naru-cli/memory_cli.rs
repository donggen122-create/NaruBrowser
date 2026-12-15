//! Read saved profile memories without starting the browser or mutating its files.
use super::{page_option, parse_id, profile_file, terminal_text, BAD_ARGS, OUTPUT_ERROR};
use naru_browser::{memory, profile_family::Family};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Command {
    member: Option<String>,
    verb: Verb,
}

#[derive(Debug, PartialEq, Eq)]
enum Verb {
    List { limit: usize, offset: usize },
    Show { kind: String, id: String },
    Search { query: String, limit: usize },
    Path(&'static str),
}

pub(super) fn parse(words: &[&str]) -> Result<Command, &'static str> {
    let (member, action) = match words {
        ["--profile-id", id, rest @ ..] => (Some(parse_id(id)?), rest),
        _ => (None, words),
    };
    let verb = match action {
        ["list", rest @ ..] => {
            let (mut limit, mut offset) = (None, None);
            let (pairs, remainder) = rest.as_chunks::<2>();
            for pair in pairs {
                page_option(pair[0], pair[1], &mut limit, &mut offset)?;
            }
            if !remainder.is_empty() {
                return Err(BAD_ARGS);
            }
            Verb::List {
                limit: limit.unwrap_or(50),
                offset: offset.unwrap_or(0),
            }
        }
        ["show", kind, id]
            if memory::saved_profile_file(kind).is_some() && !id.trim().is_empty() =>
        {
            Verb::Show {
                kind: (*kind).into(),
                id: (*id).into(),
            }
        }
        ["path", kind] => Verb::Path(memory::saved_profile_file(kind).ok_or(BAD_ARGS)?),
        ["search", query, tail @ ..] => {
            if query.trim().is_empty() || query.chars().take(501).count() > 500 {
                return Err("검색 문구는 1~500자로 입력하세요.");
            }
            let limit = match tail {
                [] => 10,
                ["--limit", n] if n.bytes().all(|ch| ch.is_ascii_digit()) => {
                    n.parse().map_err(|_| BAD_ARGS)?
                }
                _ => return Err(BAD_ARGS),
            };
            if !(1..=10).contains(&limit) {
                return Err("검색 결과 수는 1~10 사이로 입력하세요.");
            }
            Verb::Search {
                query: (*query).to_owned(),
                limit,
            }
        }
        _ => return Err(BAD_ARGS),
    };
    Ok(Command { member, verb })
}

fn open(folder: &Path, name: &str) -> Result<Option<(File, PathBuf)>, String> {
    profile_file::open(folder, &["naru", "ai"], name, "기억 파일")
        .map_err(|_| "선택한 프로필의 기억 파일을 읽을 수 없습니다.".to_owned())
}

pub(super) fn search(folder: &Path, id: &str, query: &str, limit: usize) -> Result<Value, String> {
    let mut result = memory::search_saved_profile(query, limit, |name| {
        Ok(open(folder, name)?.map(|(file, _)| file))
    })?;
    result["profile_id"] = json!(id);
    Ok(result)
}

fn write_items(output: &mut impl Write, rows: &[Value]) -> std::io::Result<()> {
    if rows.is_empty() {
        return writeln!(output, "표시할 기억이 없습니다.");
    }
    for row in rows {
        let kind = terminal_text(&row["kind"]);
        let id = terminal_text(&row["id"]).replace(['\n', '\t'], " ");
        let text = terminal_text(&row["text"]).replace(['\n', '\t'], " ");
        writeln!(output, "{kind}\t{id}\t{text}")?;
    }
    Ok(())
}

pub(super) fn run(
    profile: &Path,
    command: Command,
    output: &mut impl Write,
    as_json: bool,
) -> Result<(), String> {
    let (profile_id, folder) = Family::of(profile)?.member_for_read(command.member.as_deref())?;
    let catalog =
        || memory::list_saved_profile(|name| Ok(open(&folder, name)?.map(|(file, _)| file)));
    let written = match command.verb {
        Verb::List { limit, offset } => {
            let items = catalog()?;
            let total = items.len();
            let rows = &items[offset.min(total)..offset.saturating_add(limit).min(total)];
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({"ok":true,"profile_id":profile_id,"total":total,"offset":offset,"limit":limit,"items":rows})
                )
            } else {
                write_items(output, rows)
            }
        }
        Verb::Show { kind, id } => {
            let row = catalog()?
                .into_iter()
                .find(|row| row["kind"] == kind && row["id"] == id)
                .ok_or("이 프로필에서 해당 기억을 찾을 수 없습니다.")?;
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({"ok":true,"profile_id":profile_id,"item":row})
                )
            } else {
                writeln!(output, "{}", terminal_text(&row["text"]))
            }
        }
        Verb::Search { query, limit } => {
            let mut result = search(&folder, &profile_id, &query, limit)?;
            if as_json {
                result["ok"] = json!(true);
                writeln!(output, "{result}")
            } else {
                write_items(
                    output,
                    result["hits"]
                        .as_array()
                        .ok_or("검색 결과를 읽을 수 없습니다.")?,
                )
            }
        }
        Verb::Path(name) => {
            open(&folder, name)?.ok_or("이 프로필에 해당 종류의 기억 저장 파일이 없습니다.")?;
            // Return the user's absolute path; canonical Windows paths use a
            // verbatim prefix that several shell tools cannot consume.
            let path = folder.join("naru").join("ai").join(name);
            if as_json {
                writeln!(
                    output,
                    "{}",
                    json!({"ok":true,"profile_id":profile_id,"path":path})
                )
            } else {
                writeln!(output, "{}", path.display())
            }
        }
    };
    written.map_err(|_| OUTPUT_ERROR.to_owned())
}
