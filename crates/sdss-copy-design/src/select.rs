//! Selection of the new `carton_to_target` entry of each fibre, without database access.

use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use crate::db::{Candidate, CartonToTarget, CatalogidMatch, Nearby};
use crate::model::{Category, Fibre};

/// Result of [`select_carton_to_target`].
#[derive(Debug)]
pub struct Selection<'a> {
    /// The entry selected for each fibre, by assignment pk.
    pub selected: BTreeMap<i64, CartonToTarget>,
    /// The fibres without any candidate entry.
    pub without: Vec<&'a Fibre>,
    /// Number of fibres assigned to an entry for a different instrument.
    pub n_mismatch: usize,
}

/// Selects a `carton_to_target` entry for each fibre, among the entries of the sdss6
/// catalogids matched to its catalogid (`matches`).
///
/// If `science_cartons` is given, the candidates of science fibres are restricted to
/// entries in those cartons. If `match_instrument` is true, the candidates are restricted
/// to entries with the same instrument as the fibre. Otherwise those are preferred, but
/// entries for a different instrument are used if there are no others. Then entries of
/// the sdss6 catalogids matched through the lowest `rank` of the sdss5 catalogid in the
/// `sdss_id` are preferred (rank 1 first, unknown ranks last). Among the remaining
/// candidates, the entry with the highest pk is selected.
pub fn select_carton_to_target<'a>(
    fibres: &[&'a Fibre],
    matches: &[CatalogidMatch],
    c2t: &[CartonToTarget],
    match_instrument: bool,
    science_cartons: Option<&[String]>,
) -> Selection<'a> {
    // The new catalogids of each sdss5 catalogid, with their rank.
    let mut new_catalogids: HashMap<i64, Vec<(i64, i32)>> = HashMap::new();
    for m in matches {
        new_catalogids
            .entry(m.catalogid)
            .or_default()
            .push((m.new_catalogid, m.rank.unwrap_or(i32::MAX)));
    }
    let mut c2t_by_catalogid: HashMap<i64, Vec<&CartonToTarget>> = HashMap::new();
    for entry in c2t {
        c2t_by_catalogid
            .entry(entry.catalogid)
            .or_default()
            .push(entry);
    }

    let mut selection = Selection {
        selected: BTreeMap::new(),
        without: Vec::new(),
        n_mismatch: 0,
    };

    for &fibre in fibres {
        let allowed_carton = |entry: &CartonToTarget| {
            fibre.category != Category::Science
                || science_cartons.is_none_or(|cartons| cartons.contains(&entry.carton))
        };
        // (instrument mismatch, rank, entry); same instrument first, then the lowest
        // rank, then the highest pk.
        let best = new_catalogids
            .get(&fibre.catalogid)
            .into_iter()
            .flatten()
            .flat_map(|&(new, rank)| {
                c2t_by_catalogid
                    .get(&new)
                    .into_iter()
                    .flatten()
                    .map(move |entry| (entry.instrument != fibre.instrument, rank, *entry))
            })
            .filter(|(mismatch, _, entry)| {
                !(match_instrument && *mismatch) && allowed_carton(entry)
            })
            .max_by_key(|(mismatch, rank, entry)| (!mismatch, Reverse(*rank), entry.pk));
        let Some((mismatch, _, entry)) = best else {
            selection.without.push(fibre);
            continue;
        };
        if mismatch {
            selection.n_mismatch += 1;
        }
        selection
            .selected
            .insert(fibre.assignment_pk, entry.clone());
    }

    selection
}

/// The `carton_to_target` entries (`c2t`) of the targets near each fibre (`nearby`) that
/// can replace its target: those in `cartons` and with the instrument of the fibre.
pub fn build_candidates(
    fibres: &[&Fibre],
    nearby: &[Nearby],
    c2t: &[CartonToTarget],
    cartons: &[String],
) -> Vec<Candidate> {
    let fibres: HashMap<i64, &Fibre> = fibres
        .iter()
        .map(|fibre| (fibre.assignment_pk, *fibre))
        .collect();
    let mut c2t_by_catalogid: HashMap<i64, Vec<&CartonToTarget>> = HashMap::new();
    for entry in c2t {
        c2t_by_catalogid
            .entry(entry.catalogid)
            .or_default()
            .push(entry);
    }

    let mut candidates = Vec::new();
    for target in nearby {
        let Some(fibre) = fibres.get(&target.assignment_pk) else {
            continue;
        };
        for entry in c2t_by_catalogid
            .get(&target.catalogid)
            .into_iter()
            .flatten()
        {
            if entry.instrument != fibre.instrument {
                continue;
            }
            let Some(position) = cartons.iter().position(|carton| *carton == entry.carton) else {
                continue;
            };
            let rank = if entry.carton == fibre.carton {
                0
            } else {
                position + 1
            };
            candidates.push(Candidate {
                assignment_pk: target.assignment_pk,
                c2t: (*entry).clone(),
                distance: target.distance,
                rank,
            });
        }
    }
    candidates
}

/// Assigns to each fibre one of the nearby `candidates` that replace its target.
///
/// Targets in the same carton as the original target are preferred; after that, targets
/// in the order of the cartons given (`rank`). Among targets with the same preference,
/// the nearest one is chosen. A target is not assigned to more than one fibre in a
/// design, nor to a fibre if its catalogid is already used in the design (`used`, pairs
/// of design_id and new catalogid). The match is greedy within each design, by
/// preference and then by distance.
///
/// Returns the entry and the distance of the replacement of each fibre, by assignment pk.
pub fn replace_by_position(
    fibres: &[&Fibre],
    mut candidates: Vec<Candidate>,
    used: &HashSet<(i64, i64)>,
) -> BTreeMap<i64, (CartonToTarget, f64)> {
    let design_ids: HashMap<i64, i64> = fibres
        .iter()
        .map(|fibre| (fibre.assignment_pk, fibre.design_id))
        .collect();
    let design_of = |candidate: &Candidate| design_ids.get(&candidate.assignment_pk).copied();

    candidates.retain(|candidate| {
        design_of(candidate)
            .is_some_and(|design_id| !used.contains(&(design_id, candidate.c2t.catalogid)))
    });
    candidates.sort_by(|a, b| {
        design_of(a)
            .cmp(&design_of(b))
            .then(a.rank.cmp(&b.rank))
            .then(a.distance.total_cmp(&b.distance))
            .then(a.assignment_pk.cmp(&b.assignment_pk))
            .then(a.c2t.pk.cmp(&b.c2t.pk))
    });

    // The same target can appear more than once if it is in several cartons, so
    // uniqueness is enforced on the catalogid.
    let mut used_targets: HashSet<(i64, i64)> = HashSet::new();
    let mut replaced = BTreeMap::new();
    for candidate in candidates {
        let Some(design_id) = design_of(&candidate) else {
            continue;
        };
        if replaced.contains_key(&candidate.assignment_pk)
            || used_targets.contains(&(design_id, candidate.c2t.catalogid))
        {
            continue;
        }
        used_targets.insert((design_id, candidate.c2t.catalogid));
        replaced.insert(
            candidate.assignment_pk,
            (candidate.c2t, candidate.distance),
        );
    }
    replaced
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fibre(pk: i64, design_id: i64, catalogid: i64, instrument: &str, carton: &str) -> Fibre {
        Fibre {
            assignment_pk: pk,
            design_id,
            holeid: format!("R0C{pk}"),
            observatory: "APO".into(),
            instrument: instrument.into(),
            catalogid,
            ra: Some(10.0),
            dec: Some(20.0),
            carton: carton.into(),
            category: Category::from_carton(carton),
        }
    }

    fn c2t(pk: i64, catalogid: i64, instrument: &str, carton: &str) -> CartonToTarget {
        CartonToTarget {
            pk,
            catalogid,
            instrument: instrument.into(),
            carton: carton.into(),
        }
    }

    /// Matches with rank 1, from pairs of sdss5 and sdss6 catalogids.
    fn matches(pairs: &[(i64, i64)]) -> Vec<CatalogidMatch> {
        pairs
            .iter()
            .map(|&(catalogid, new_catalogid)| CatalogidMatch {
                catalogid,
                new_catalogid,
                rank: Some(1),
            })
            .collect()
    }

    #[test]
    fn select_same_instrument() {
        let f1 = fibre(1, 10, 100, "BOSS", "science_a");
        let f2 = fibre(2, 10, 200, "APOGEE", "science_a");
        let f3 = fibre(3, 10, 300, "BOSS", "science_a");
        let fibres = [&f1, &f2, &f3];
        let matches = matches(&[(100, 1100), (200, 1200), (300, 1300)]);
        let entries = [
            c2t(11, 1100, "BOSS", "science_a"),
            c2t(12, 1100, "APOGEE", "science_a"),
            c2t(21, 1200, "BOSS", "science_a"),
            c2t(31, 1300, "BOSS", "science_b"),
        ];

        let sel = select_carton_to_target(&fibres, &matches, &entries, true, None);
        assert_eq!(sel.selected[&1].pk, 11);
        assert_eq!(sel.selected[&3].pk, 31);
        assert_eq!(sel.without, [&f2]);
        assert_eq!(sel.n_mismatch, 0);

        // The other instrument is used if there is nothing else.
        let sel = select_carton_to_target(&fibres, &matches, &entries, false, None);
        assert_eq!(sel.selected[&1].pk, 11);
        assert_eq!(sel.selected[&2].pk, 21);
        assert!(sel.without.is_empty());
        assert_eq!(sel.n_mismatch, 1);

        // Science cartons.
        let cartons = ["science_a".to_owned()];
        let sel = select_carton_to_target(&fibres, &matches, &entries, true, Some(&cartons));
        assert_eq!(
            sel.selected.keys().copied().collect::<Vec<_>>(),
            [1]
        );
        assert_eq!(sel.without, [&f2, &f3]);
    }

    #[test]
    fn science_cartons_do_not_apply_to_skies() {
        let sky = fibre(1, 10, 100, "BOSS", "ops_sky_boss");
        let entries = [c2t(11, 1100, "BOSS", "ops_sky_boss_best")];
        let cartons = ["science_a".to_owned()];
        let sel = select_carton_to_target(
            &[&sky],
            &matches(&[(100, 1100)]),
            &entries,
            true,
            Some(&cartons),
        );
        assert_eq!(sel.selected[&1].pk, 11);
    }

    #[test]
    fn select_highest_pk() {
        let f1 = fibre(1, 10, 100, "BOSS", "science_a");
        // Two sdss6 catalogids for the same sdss5 one, and two entries for one of them.
        let matches = matches(&[(100, 1100), (100, 1101)]);
        let entries = [
            c2t(11, 1100, "BOSS", "science_a"),
            c2t(13, 1100, "BOSS", "science_b"),
            c2t(12, 1101, "BOSS", "science_a"),
            c2t(14, 1101, "APOGEE", "science_a"),
        ];
        // The highest pk with the same instrument, also when the other one is allowed.
        for match_instrument in [true, false] {
            let sel = select_carton_to_target(&[&f1], &matches, &entries, match_instrument, None);
            assert_eq!(sel.selected[&1].pk, 13);
            assert_eq!(sel.n_mismatch, 0);
        }
    }

    #[test]
    fn select_lowest_rank() {
        let f1 = fibre(1, 10, 100, "BOSS", "science_a");
        let m = |new_catalogid, rank| CatalogidMatch {
            catalogid: 100,
            new_catalogid,
            rank,
        };
        // The sdss5 catalogid has rank 2 in the sdss_id of 1101, rank 1 in that of 1100,
        // and an unknown rank in that of 1102.
        let matches = [m(1100, Some(1)), m(1101, Some(2)), m(1102, None)];
        let entries = [
            c2t(11, 1100, "BOSS", "science_a"),
            c2t(12, 1100, "APOGEE", "science_a"),
            c2t(21, 1101, "BOSS", "science_b"),
            c2t(31, 1102, "BOSS", "science_c"),
        ];
        // Rank 1 is preferred over higher pks.
        let sel = select_carton_to_target(&[&f1], &matches, &entries, true, None);
        assert_eq!(sel.selected[&1].pk, 11);
        // The same instrument is preferred over a lower rank.
        let sel = select_carton_to_target(&[&f1], &matches, &entries[1..], false, None);
        assert_eq!(sel.selected[&1].pk, 21);
        // Other ranks are used when the rank-1 catalogid has no suitable entry, and an
        // unknown rank comes last.
        let cartons = ["science_b".to_owned(), "science_c".to_owned()];
        let sel = select_carton_to_target(&[&f1], &matches, &entries, true, Some(&cartons));
        assert_eq!(sel.selected[&1].pk, 21);
        let cartons = ["science_c".to_owned()];
        let sel = select_carton_to_target(&[&f1], &matches, &entries, true, Some(&cartons));
        assert_eq!(sel.selected[&1].pk, 31);
    }

    fn candidate(pk: i64, c2t_pk: i64, catalogid: i64, distance: f64, rank: usize) -> Candidate {
        Candidate {
            assignment_pk: pk,
            c2t: c2t(c2t_pk, catalogid, "BOSS", "ops_sky_boss_best"),
            distance,
            rank,
        }
    }

    #[test]
    fn candidates() {
        let f1 = fibre(1, 10, 100, "BOSS", "ops_sky_boss_best");
        let f2 = fibre(2, 10, 200, "APOGEE", "ops_sky_apogee_best");
        let nearby = [
            Nearby {
                assignment_pk: 1,
                catalogid: 1000,
                distance: 1.0,
            },
            Nearby {
                assignment_pk: 1,
                catalogid: 1001,
                distance: 2.0,
            },
            Nearby {
                assignment_pk: 2,
                catalogid: 1000,
                distance: 3.0,
            },
            // Not a fibre being replaced.
            Nearby {
                assignment_pk: 9,
                catalogid: 1000,
                distance: 3.0,
            },
        ];
        let entries = [
            c2t(51, 1000, "BOSS", "ops_sky_boss_best"),
            c2t(52, 1000, "BOSS", "ops_sky_boss_good"),
            c2t(53, 1000, "APOGEE", "ops_sky_apogee_good"),
            // Not in the cartons.
            c2t(54, 1001, "BOSS", "science"),
        ];
        let cartons = [
            "ops_sky_boss_good".to_owned(),
            "ops_sky_apogee_good".to_owned(),
            "ops_sky_boss_best".to_owned(),
        ];
        let mut candidates = build_candidates(&[&f1, &f2], &nearby, &entries, &cartons);
        candidates.sort_by_key(|c| (c.assignment_pk, c.c2t.pk));
        let summary: Vec<(i64, i64, usize, f64)> = candidates
            .iter()
            .map(|c| (c.assignment_pk, c.c2t.pk, c.rank, c.distance))
            .collect();
        // Same carton: rank 0; otherwise the position in the cartons, from 1.
        assert_eq!(
            summary,
            [(1, 51, 0, 1.0), (1, 52, 1, 1.0), (2, 53, 2, 3.0)]
        );
    }

    #[test]
    fn replace() {
        let f1 = fibre(1, 10, 100, "BOSS", "ops_sky_boss");
        let f2 = fibre(2, 10, 200, "BOSS", "ops_sky_boss");
        let f3 = fibre(3, 20, 300, "BOSS", "ops_sky_boss");
        let f4 = fibre(4, 10, 400, "BOSS", "ops_sky_boss");
        let candidates = vec![
            // f1 and f2 both want target 1000; f2 is nearer, so f1 gets 1001.
            candidate(1, 51, 1000, 2.0, 1),
            candidate(1, 52, 1001, 5.0, 1),
            candidate(2, 51, 1000, 1.0, 1),
            // A worse rank loses even if nearer.
            candidate(2, 53, 1002, 0.1, 2),
            // The same target can be used in another design.
            candidate(3, 51, 1000, 3.0, 1),
            // Already used in design 10.
            candidate(4, 54, 1003, 1.0, 0),
        ];
        let used = HashSet::from([(10, 1003)]);
        let replaced = replace_by_position(&[&f1, &f2, &f3, &f4], candidates, &used);
        assert_eq!(replaced[&1].0.catalogid, 1001);
        assert_eq!(replaced[&1].1, 5.0);
        assert_eq!(replaced[&2].0.catalogid, 1000);
        assert_eq!(replaced[&3].0.catalogid, 1000);
        assert!(!replaced.contains_key(&4));
    }

    #[test]
    fn replace_prefers_same_carton() {
        let f1 = fibre(1, 10, 100, "BOSS", "ops_sky_boss");
        let candidates = vec![
            candidate(1, 51, 1000, 0.5, 1),
            candidate(1, 52, 1001, 8.0, 0),
        ];
        let replaced = replace_by_position(&[&f1], candidates, &HashSet::new());
        assert_eq!(replaced[&1].0.catalogid, 1001);
    }
}
