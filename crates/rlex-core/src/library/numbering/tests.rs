use super::*;
use tear_pbt::prelude::*;

fn catalog(seasons: &[u32]) -> Catalog {
    let numbered = (1..).zip(seasons);
    Catalog {
        seasons: numbered
            .map(|(n, &count)| (n, (1..=count).collect()))
            .collect(),
    }
}

/// Every episode counted from the show's first is found again, whether or not
/// the file says its season.
#[tear_pbt::test]
fn prop_absolute_numbers_find_their_episode() {
    let seasons = gens::vec(gens::u32_range(1..=30), 1..=6);
    let pick = gens::tuple((gens::usize_range(0..=5), gens::u32_range(0..=29)));
    property((seasons, pick), |_cx, (seasons, (season, episode))| {
        let season = season % seasons.len();
        let episode = episode % seasons[season] + 1;
        let absolute = seasons[..season].iter().sum::<u32>() + episode;
        let catalog = catalog(&seasons);
        let place = (season as u32 + 1, episode);

        // Season one's numbers are the same either way.
        let found = catalog.find(None, absolute).unwrap_or((1, absolute));
        prop_assert_eq!(found, place);
        // The catalog's own numbers win over counting.
        let found = catalog.find(Some(place.0), absolute);
        if absolute <= seasons[season] {
            prop_assert_eq!(found, None);
        } else {
            prop_assert_eq!(found, Some(place));
        }
        prop_assert_eq!(catalog.find(Some(place.0), episode), None);
        let all: u32 = seasons.iter().sum();
        prop_assert_eq!(catalog.find(None, all + 1), None);
        prop_assert_eq!(catalog.find(Some(0), absolute), None);
    })
    .check();
}
