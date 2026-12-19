//! Searching the applications the user can start. Names are matched with the same tiers
//! as file names. Generic names and keywords come after the word-start name matches, and
//! are not highlighted. The platform's list is turned into `App`s by the engine, so this
//! crate does not depend on `spotcast-platform`.

use std::collections::HashMap;
use std::ops::Range;

use crate::names::byte_ranges;
use crate::names::matching::{self, AppMatch};
use crate::usage::Usage;

/// An application that can be started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct App {
    /// Unique among the apps of one index. Given to the launcher to start the app.
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub keywords: Vec<String>,
    pub icon: Option<String>,
}

/// One application found by a search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppHit {
    pub id: String,
    pub name: String,
    pub comment: Option<String>,
    pub icon: Option<String>,
    /// Byte ranges in `name` that matched, sorted and merged. Empty for a match on the
    /// generic name or a keyword.
    pub matched: Vec<Range<usize>>,
}

/// The applications of one list, sorted by id.
#[derive(Debug, Default, Clone)]
pub struct AppIndex {
    apps: Vec<App>,
}

impl AppIndex {
    /// Builds the index. When two apps have the same id, the first one is kept.
    pub fn new(mut apps: Vec<App>) -> Self {
        apps.sort_by(|a, b| a.id.cmp(&b.id));
        apps.dedup_by(|later, first| later.id == first.id);
        AppIndex { apps }
    }

    pub fn len(&self) -> usize {
        self.apps.len()
    }

    pub fn is_empty(&self) -> bool {
        self.apps.is_empty()
    }

    /// True if an app with this id is in the index.
    pub fn contains(&self, id: &str) -> bool {
        self.apps
            .binary_search_by(|app| app.id.as_str().cmp(id))
            .is_ok()
    }

    /// The best apps for `query`, at most `limit`. A blank query gives every app, ordered
    /// by usage. Otherwise the order is: match tier, then usage, then match score, then
    /// name, then id.
    pub fn search(
        &self,
        query: &str,
        usage: &HashMap<String, Usage>,
        now: i64,
        limit: usize,
    ) -> Vec<AppHit> {
        if limit == 0 {
            return Vec::new();
        }
        let blank = query.chars().all(|c| c.is_whitespace() || c.is_control());
        let mut ranked: Vec<Ranked<'_>> = self
            .apps
            .iter()
            .filter_map(|app| {
                let hit = if blank {
                    None
                } else {
                    let meta = format!(
                        "{} {}",
                        app.generic_name.as_deref().unwrap_or(""),
                        app.keywords.join(" ")
                    );
                    Some(matching::app_match(&app.name, &meta, query)?)
                };
                let usage = usage.get(&app.id).map_or(0.0, |u| u.score_at(now));
                Some(Ranked { app, hit, usage })
            })
            .collect();
        ranked.sort_by(order);
        ranked.truncate(limit);
        ranked
            .into_iter()
            .map(|r| AppHit {
                id: r.app.id.clone(),
                name: r.app.name.clone(),
                comment: r.app.comment.clone(),
                icon: r.app.icon.clone(),
                matched: r
                    .hit
                    .map(|m| byte_ranges(&r.app.name, m.ranges))
                    .unwrap_or_default(),
            })
            .collect()
    }
}

struct Ranked<'a> {
    app: &'a App,
    /// None for a blank query, which matches everything equally.
    hit: Option<AppMatch>,
    usage: f64,
}

fn order(a: &Ranked<'_>, b: &Ranked<'_>) -> std::cmp::Ordering {
    let rank = |r: &Ranked<'_>| r.hit.as_ref().map_or(0, AppMatch::rank);
    let score = |r: &Ranked<'_>| r.hit.as_ref().map_or(0, |m| m.score);
    rank(a)
        .cmp(&rank(b))
        .then_with(|| b.usage.total_cmp(&a.usage))
        .then_with(|| score(b).cmp(&score(a)))
        .then_with(|| a.app.name.to_lowercase().cmp(&b.app.name.to_lowercase()))
        .then_with(|| a.app.name.cmp(&b.app.name))
        .then_with(|| a.app.id.cmp(&b.app.id))
}

#[cfg(test)]
mod tests;
