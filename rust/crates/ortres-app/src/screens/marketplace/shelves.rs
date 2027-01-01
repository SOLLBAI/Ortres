//! Trending, Popular and New: the parts of Discover that come from the daily file.

use super::{ItemStats, MarketplaceItem, strings as s};

const CARDS: usize = 6;
const NEW_FOR_MS: i64 = 30 * 86_400_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shelf {
    Trending,
    Popular,
    New,
}

fn stats(item: &MarketplaceItem) -> Option<&ItemStats> {
    item.stats.as_ref()
}

fn added_ms(item: &MarketplaceItem) -> Option<i64> {
    ortres_shared::date_parse::date_parse(stats(item)?.added_at.as_deref()?)
}

impl Shelf {
    /// As they stand on the page.
    pub const ALL: [Self; 3] = [Self::Trending, Self::Popular, Self::New];

    pub fn label(self) -> &'static str {
        match self {
            Self::Trending => s::TRENDING,
            Self::Popular => s::POPULAR,
            Self::New => s::NEW,
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::Trending => s::TRENDING_DESC,
            Self::Popular => s::POPULAR_DESC,
            Self::New => s::NEW_DESC,
        }
    }

    /// What orders the shelf, the highest first; `None` for an item that is not on it.
    fn rank(self, item: &MarketplaceItem, now_ms: i64) -> Option<i64> {
        let count = |count: u64| i64::try_from(count).ok();
        match self {
            Self::Trending => count(stats(item)?.new_stars.filter(|new| *new > 0)?),
            Self::Popular => count(stats(item)?.stars.filter(|stars| *stars > 0)?),
            Self::New => added_ms(item).filter(|at| now_ms - at <= NEW_FOR_MS),
        }
    }

    /// Everything on the shelf, in its order.
    pub fn list(self, items: &[MarketplaceItem], now_ms: i64) -> Vec<MarketplaceItem> {
        let mut ranked: Vec<_> = (items.iter())
            .filter_map(|item| Some((self.rank(item, now_ms)?, item)))
            .collect();
        ranked.sort_by_key(|(rank, _)| std::cmp::Reverse(*rank));
        ranked.into_iter().map(|(_, item)| item.clone()).collect()
    }

    /// The number a card of the shelf shows.
    pub fn note(self, item: &MarketplaceItem) -> Option<String> {
        match self {
            Self::Trending => stats(item)?.new_stars.map(s::new_stars),
            Self::Popular => stats(item)?.stars.map(s::stars),
            Self::New => None,
        }
    }
}

/// The first cards of each shelf, an item on one shelf only and no shelf without cards.
pub fn shelves(items: &[MarketplaceItem], now_ms: i64) -> Vec<(Shelf, Vec<MarketplaceItem>)> {
    let mut taken: Vec<String> = Vec::new();
    let mut take = |shelf: Shelf| {
        let mut cards = shelf.list(items, now_ms);
        cards.retain(|item| !taken.contains(&item.id));
        cards.truncate(CARDS);
        taken.extend(cards.iter().map(|item| item.id.clone()));
        cards
    };
    let trending = take(Shelf::Trending);
    let new = take(Shelf::New);
    let popular = take(Shelf::Popular);
    Shelf::ALL
        .into_iter()
        .zip([trending, popular, new])
        .filter(|(_, cards)| !cards.is_empty())
        .collect()
}
