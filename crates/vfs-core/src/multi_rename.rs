//! Pure Multi-Rename engine with regex find/replace, template tokens
//! (`{name}`, `{ext}`, `{n}`, `{n:03}`, `{date}`), case transforms, live
//! preview and collision detection.

use std::{collections::HashMap, path::Path};

use chrono::{DateTime, Local};
use regex::Regex;

use crate::{entry::FileEntry, uri::VfsUri};

/// Case transformation applied to the filename stem.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum CaseMode {
    #[default]
    Keep,
    Lower,
    Upper,
    Title,
}

impl CaseMode {
    pub const ALL: [CaseMode; 4] = [
        CaseMode::Keep,
        CaseMode::Lower,
        CaseMode::Upper,
        CaseMode::Title,
    ];

    pub fn label(self) -> &'static str {
        match self {
            CaseMode::Keep => "Keep",
            CaseMode::Lower => "lowercase",
            CaseMode::Upper => "UPPERCASE",
            CaseMode::Title => "Title Case",
        }
    }
}

/// Configuration for a multi-rename preview & execution pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiRenameSpec {
    /// Optional template (e.g. `photo_{n:03}{ext}`). When empty, uses the
    /// original filename with find/replace, prefix/suffix and case transforms.
    pub template: String,
    pub find: String,
    pub replace: String,
    pub use_regex: bool,
    pub prefix: String,
    pub suffix: String,
    pub case_mode: CaseMode,
    pub start_index: usize,
    pub step: usize,
}

impl Default for MultiRenameSpec {
    fn default() -> Self {
        Self {
            template: String::new(),
            find: String::new(),
            replace: String::new(),
            use_regex: false,
            prefix: String::new(),
            suffix: String::new(),
            case_mode: CaseMode::Keep,
            start_index: 1,
            step: 1,
        }
    }
}

/// Status of one preview row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenameRowStatus {
    Unchanged,
    Ready,
    Invalid(String),
    Conflict,
}

/// One item in the live preview table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiRenamePreviewRow {
    pub original_uri: VfsUri,
    pub original_name: String,
    pub new_name: String,
    pub new_uri: VfsUri,
    pub status: RenameRowStatus,
}

/// Full preview result for a batch of entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MultiRenamePlan {
    pub rows: Vec<MultiRenamePreviewRow>,
    pub regex_error: Option<String>,
    pub has_conflicts: bool,
    pub changed_count: usize,
}

/// Compute a live preview plan for `entries` under `spec`.
pub fn preview_multi_rename(
    entries: &[FileEntry],
    spec: &MultiRenameSpec,
    now: DateTime<Local>,
) -> MultiRenamePlan {
    let compiled_regex = if spec.use_regex && !spec.find.is_empty() {
        match Regex::new(&spec.find) {
            Ok(re) => Some(re),
            Err(err) => {
                let rows = entries
                    .iter()
                    .map(|e| MultiRenamePreviewRow {
                        original_uri: e.uri.clone(),
                        original_name: e.name.clone(),
                        new_name: e.name.clone(),
                        new_uri: e.uri.clone(),
                        status: RenameRowStatus::Unchanged,
                    })
                    .collect();
                return MultiRenamePlan {
                    rows,
                    regex_error: Some(err.to_string()),
                    has_conflicts: false,
                    changed_count: 0,
                };
            }
        }
    } else {
        None
    };

    let step = spec.step.max(1);
    let mut rows = Vec::with_capacity(entries.len());

    for (idx, entry) in entries.iter().enumerate() {
        let seq = spec.start_index.saturating_add(idx.saturating_mul(step));
        let (stem, dot_ext) = split_stem_and_ext(&entry.name, entry.is_dir());
        let date_str = entry
            .modified
            .map(DateTime::<Local>::from)
            .unwrap_or(now)
            .format("%Y-%m-%d")
            .to_string();

        let mut new_name = if !spec.template.trim().is_empty() {
            apply_template(&spec.template, &stem, &dot_ext, seq, &date_str)
        } else {
            let replaced = if let Some(re) = &compiled_regex {
                re.replace_all(&stem, spec.replace.as_str()).into_owned()
            } else if !spec.find.is_empty() {
                stem.replace(&spec.find, &spec.replace)
            } else {
                stem.clone()
            };
            let cased = apply_case(&replaced, spec.case_mode);
            format!("{}{}{}{}", spec.prefix, cased, spec.suffix, dot_ext)
        };

        // Also allow find/replace on top of a template if both are provided.
        if !spec.template.trim().is_empty() && !spec.find.is_empty() {
            new_name = if let Some(re) = &compiled_regex {
                re.replace_all(&new_name, spec.replace.as_str()).into_owned()
            } else {
                new_name.replace(&spec.find, &spec.replace)
            };
        }

        let parent = entry
            .uri
            .parent()
            .unwrap_or_else(|| entry.uri.with_path("/"));
        let status = if new_name.trim().is_empty() {
            RenameRowStatus::Invalid("Name cannot be empty".into())
        } else if new_name.contains('/') || new_name.contains('\0') {
            RenameRowStatus::Invalid("Name cannot contain '/'".into())
        } else if new_name == entry.name {
            RenameRowStatus::Unchanged
        } else {
            RenameRowStatus::Ready
        };
        let new_uri = if matches!(status, RenameRowStatus::Ready) {
            parent.join(&new_name)
        } else {
            entry.uri.clone()
        };
        rows.push(MultiRenamePreviewRow {
            original_uri: entry.uri.clone(),
            original_name: entry.name.clone(),
            new_name,
            new_uri,
            status,
        });
    }

    // Detect duplicate target URIs within the batch.
    let mut counts: HashMap<VfsUri, usize> = HashMap::new();
    for row in &rows {
        *counts.entry(row.new_uri.clone()).or_default() += 1;
    }
    let mut has_conflicts = false;
    let mut changed_count = 0;
    for row in &mut rows {
        if counts.get(&row.new_uri).copied().unwrap_or(0) > 1 {
            row.status = RenameRowStatus::Conflict;
            has_conflicts = true;
        } else if matches!(row.status, RenameRowStatus::Invalid(_)) {
            has_conflicts = true;
        } else if matches!(row.status, RenameRowStatus::Ready) {
            changed_count += 1;
        }
    }

    MultiRenamePlan {
        rows,
        regex_error: None,
        has_conflicts,
        changed_count,
    }
}

/// Convert a batch of `(from, to)` renames into a collision-safe ordered
/// sequence of steps.
///
/// If any target URI is also the source of another rename in the batch (chain
/// `a -> b, b -> c` or swap `a -> b, b -> a`), affected sources are staged to a
/// unique temporary sibling name first and moved to their final names in a
/// second pass, so sequential execution never collides or clobbers data.
pub fn plan_two_phase_renames(pairs: &[(VfsUri, VfsUri)]) -> Vec<(VfsUri, VfsUri)> {
    use std::collections::HashSet;

    let active: Vec<(VfsUri, VfsUri)> = pairs
        .iter()
        .filter(|(from, to)| from != to)
        .cloned()
        .collect();
    if active.len() <= 1 {
        return active;
    }

    let sources: HashSet<&VfsUri> = active.iter().map(|(from, _)| from).collect();
    let has_overlap = active.iter().any(|(_, to)| sources.contains(to));
    if !has_overlap {
        return active;
    }

    let mut phase1 = Vec::with_capacity(active.len());
    let mut phase2 = Vec::with_capacity(active.len());
    for (idx, (from, to)) in active.into_iter().enumerate() {
        let parent = from.parent().unwrap_or_else(|| from.with_path("/"));
        let tmp_name = format!(".veloce-rename-tmp-{idx}-{}", from.file_name());
        let tmp = parent.join(&tmp_name);
        phase1.push((from, tmp.clone()));
        phase2.push((tmp, to));
    }
    phase1.extend(phase2);
    phase1
}

fn split_stem_and_ext(name: &str, is_dir: bool) -> (String, String) {
    if is_dir {
        return (name.to_string(), String::new());
    }
    let p = Path::new(name);
    let stem = p
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name)
        .to_string();
    let ext = p
        .extension()
        .and_then(|s| s.to_str())
        .filter(|e| !e.is_empty())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    (stem, ext)
}

fn apply_template(template: &str, stem: &str, dot_ext: &str, seq: usize, date: &str) -> String {
    let mut out = String::with_capacity(template.len() + stem.len() + 8);
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            out.push_str(&rest[open..]);
            return out;
        };
        let token = &after[..close];
        match token {
            "name" => out.push_str(stem),
            "ext" => out.push_str(dot_ext),
            "date" => out.push_str(date),
            "n" => out.push_str(&seq.to_string()),
            other if other.starts_with("n:") => {
                let width = other
                    .trim_start_matches("n:")
                    .trim_start_matches('0')
                    .parse::<usize>()
                    .unwrap_or(1)
                    .clamp(1, 10);
                out.push_str(&format!("{seq:0width$}"));
            }
            unknown => {
                out.push('{');
                out.push_str(unknown);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    out
}

fn apply_case(input: &str, mode: CaseMode) -> String {
    match mode {
        CaseMode::Keep => input.to_string(),
        CaseMode::Lower => input.to_lowercase(),
        CaseMode::Upper => input.to_uppercase(),
        CaseMode::Title => {
            let mut out = String::with_capacity(input.len());
            let mut start_word = true;
            for ch in input.chars() {
                if ch.is_alphanumeric() {
                    if start_word {
                        for up in ch.to_uppercase() {
                            out.push(up);
                        }
                        start_word = false;
                    } else {
                        for low in ch.to_lowercase() {
                            out.push(low);
                        }
                    }
                } else {
                    out.push(ch);
                    start_word = true;
                }
            }
            out
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::entry::FileKind;
    use chrono::TimeZone;

    fn file(name: &str) -> FileEntry {
        FileEntry {
            uri: VfsUri::local(format!("/tmp/{name}")),
            name: name.to_string(),
            kind: FileKind::File,
            size: 10,
            modified: None,
            created: None,
            permissions: None,
            mime_type: None,
        }
    }

    #[test]
    fn template_tokens_and_padded_numbers_work() {
        let now = Local.with_ymd_and_hms(2026, 12, 25, 12, 0, 0).unwrap();
        let entries = vec![file("IMG_1.jpg"), file("IMG_2.jpg")];
        let spec = MultiRenameSpec {
            template: "{date}_trip_{n:03}{ext}".into(),
            start_index: 1,
            step: 1,
            ..Default::default()
        };
        let plan = preview_multi_rename(&entries, &spec, now);
        assert!(!plan.has_conflicts);
        assert_eq!(plan.changed_count, 2);
        assert_eq!(plan.rows[0].new_name, "2026-12-25_trip_001.jpg");
        assert_eq!(plan.rows[1].new_name, "2026-12-25_trip_002.jpg");
    }

    #[test]
    fn regex_replace_and_case_transform_work() {
        let now = Local::now();
        let entries = vec![file("hello_world_01.txt")];
        let spec = MultiRenameSpec {
            find: r"_(\d+)$".into(),
            replace: "-v$1".into(),
            use_regex: true,
            case_mode: CaseMode::Title,
            prefix: "doc-".into(),
            ..Default::default()
        };
        let plan = preview_multi_rename(&entries, &spec, now);
        assert!(plan.regex_error.is_none());
        assert_eq!(plan.rows[0].new_name, "doc-Hello_World-V01.txt");
    }

    #[test]
    fn detects_collisions_and_invalid_regex() {
        let now = Local::now();
        let entries = vec![file("a.txt"), file("b.txt")];
        let dup_spec = MultiRenameSpec {
            template: "same{ext}".into(),
            ..Default::default()
        };
        let dup_plan = preview_multi_rename(&entries, &dup_spec, now);
        assert!(dup_plan.has_conflicts);
        assert!(dup_plan
            .rows
            .iter()
            .all(|r| r.status == RenameRowStatus::Conflict));

        let bad_regex = MultiRenameSpec {
            find: "[unclosed".into(),
            use_regex: true,
            ..Default::default()
        };
        let err_plan = preview_multi_rename(&entries, &bad_regex, now);
        assert!(err_plan.regex_error.is_some());
    }

    #[test]
    fn two_phase_planner_handles_independent_chain_and_swap_renames() {
        let a = VfsUri::local("/d/a");
        let b = VfsUri::local("/d/b");
        let c = VfsUri::local("/d/c");
        let d = VfsUri::local("/d/d");

        // Independent renames need only 1 pass.
        let indep = plan_two_phase_renames(&[(a.clone(), c.clone()), (b.clone(), d.clone())]);
        assert_eq!(indep.len(), 2);

        // Chain `a -> b, b -> c` stages via temp names so nothing collides.
        let chain = plan_two_phase_renames(&[(a.clone(), b.clone()), (b.clone(), c.clone())]);
        assert_eq!(chain.len(), 4);
        assert_eq!(chain[0].0, a);
        assert_eq!(chain[2].1, b);
        assert_eq!(chain[3].1, c);

        // Swap `a -> b, b -> a` also succeeds cleanly in two phases.
        let swap = plan_two_phase_renames(&[(a.clone(), b.clone()), (b.clone(), a.clone())]);
        assert_eq!(swap.len(), 4);
        assert_eq!(swap[2].1, b);
        assert_eq!(swap[3].1, a);
    }
}
