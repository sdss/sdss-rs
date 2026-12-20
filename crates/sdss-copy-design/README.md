# sdss-copy-design

Copies an SDSS-V design from `sdss5db.targetdb` to `sdss6db.targetdb`, once or several times with different design_ids, matching its targets to the SDSS-VI catalogue.

## Installation

```console
cargo install --git https://github.com/sdss/sdss-rs sdss-copy-design
```

This installs the `sdss-copy-design` binary in `~/.cargo/bin`. See the [main README](../../README.md#installing-the-command-line-tools) for how to install a specific version or to a different location.

## Usage

```console
sdss-copy-design 781874 --new-design-ids 1 --xmatch-plan 2.0.2 \
    --sdss5db postgresql://sdss_user@localhost/sdss5db \
    --sdss6db postgresql://sdss_user@localhost/sdss6db
sdss-copy-design 781874 -N 100-200,250 --xmatch-plan 2.0.2 --sdss5db ... --sdss6db ... \
    --allow-replacements --sky-cartons ops_sky_boss_best,ops_sky_apogee_best \
    --std-cartons ops_std_boss_gdr3phot,ops_std_apogee \
    --allow-unmatched --output fibres.parquet --dry-run
sdss-copy-design --input fibres.parquet -N 100-200,250 --sdss6db ...  # load a previous output
```

> [!WARNING]
> `--priority` and `--cadence` overwrite the `priority` and `cadence_pk` of existing `carton_to_target` entries, which are shared with other designs. See [Overwriting `carton_to_target` entries](#overwriting-carton_to_target-entries).

| Option | Environment variable | Default |
| --- | --- | --- |
| `DESIGN_ID` (positional: the sdss5db design_id to copy) | | required, except with `--input` |
| `-i`, `--input FILE` (load the design and its new assignments from a Parquet file written with `--output`, instead of sdss5db; see [Loading a design from a Parquet file](#loading-a-design-from-a-parquet-file)) | | none |
| `-N`, `--new-design-ids` (the new sdss6db design_ids: single ids or inclusive ranges like `100-200`; repeat or separate with commas; the design is copied once for each) | | required, unless `--new-design-count` is used |
| `--new-design-count` (instead of `--new-design-ids`: copy the design this number of times, with consecutive design_ids after the largest design_id in sdss6db) | | none |
| `--sdss5db` (URI of sdss5db) | `SDSS_COPY_DESIGN_SDSS5DB` | required, except with `--input` |
| `--sdss6db` (URI of sdss6db) | `SDSS_COPY_DESIGN_SDSS6DB` | required |
| `--xmatch-plan` (cross-match plan of the new catalogids, as in `catalogdb.version.plan` in sdss6db, e.g. `2.0.2`) | | required, except with `--input` |
| `--field-id` (associate the new designs with this `targetdb.field` field_id in `design_to_field`; requires `--robostrategy-plan`; see below) | | none |
| `--exposure` (`exposure` and `field_exposure` of the new designs in `design_to_field`, one per new design_id in the same order: single values or inclusive ranges like `0-5`; repeat or separate with commas; requires `--field-id`) | | after the largest exposure of the field |
| `--design-mode` (`design_mode_label` of the new designs, a `label` in `targetdb.design_mode`, e.g. `dark_rm`) | | NULL |
| `--priority` (set `carton_to_target.priority` of the entries of the new assignments; **overwrites existing entries**, see [the warning](#overwriting-carton_to_target-entries)) | | unchanged |
| `--cadence` (label of the `targetdb.cadence` to set as `carton_to_target.cadence_pk` of the entries of the new assignments; **overwrites existing entries**, see [the warning](#overwriting-carton_to_target-entries)) | | unchanged |
| `--robostrategy-plan` (sets `design.design_version_pk` to the pk of the `targetdb.version` entry with this plan and `robostrategy = true`) | | NULL |
| `--allow-unmatched` (leave unassigned the fibres that can't be matched or replaced, instead of failing) | | off |
| `--allow-instrument-mismatch` (use a `carton_to_target` entry for the other instrument if there is none for the fibre's) | | off |
| `--allow-bright-neighbours` (also use targets in `ops_bright` cartons; see [How a design is copied](#how-a-design-is-copied)) | | off |
| `--allow-replacements` (allow replacing skies and standards by position; requires `--sky-cartons` or `--std-cartons`) | | off |
| `--science-cartons` (sdss6db cartons science fibres can be assigned to) | | any |
| `--sky-cartons` (sdss6db cartons used to replace the sky fibres by position; requires `--allow-replacements`) | | none |
| `--sky-max-distance` (arcsec; requires `--sky-cartons`) | | `10` |
| `--std-cartons` (sdss6db cartons used to replace the standard fibres by position; requires `--allow-replacements`) | | none |
| `--std-max-distance` (arcsec; requires `--std-cartons`) | | `10` |
| `-o`, `--output FILE` (Parquet file with one row per fibre, which can be loaded with `--input`) | | none |
| `-n`, `--dry-run` (roll back the inserts) | | off |
| `--connect-timeout` (s) | `SDSS_COPY_DESIGN_CONNECT_TIMEOUT` | `10` |
| `--debug` (`-v` and `--verbose` are aliases) | | off |

Options that take several cartons can be repeated or take a comma-separated list. URIs use the libpq format. Passwords not in the URI are read from `~/.pgpass` (or `$PGPASSFILE`).

## How a design is copied

The fibre assignments (hole, instrument, catalogid) of the design are read from sdss5db. Each fibre is in one of three categories, from its sdss5db carton: `sky` (`ops_sky*` cartons), `standard` (`ops_std*` cartons) or `science` (all the others).

- **Matching.** The sdss5 catalogids are converted to sdss6 catalogids of the `catalogdb.version` of `--xmatch-plan` (the copy fails early if there is no version, or more than one, with that plan) by self-joining `catalogdb.sdss_id_flat` in sdss6db on `sdss_id`. Each fibre is then linked to a `carton_to_target` entry in sdss6db for the new catalogid and the same instrument (with `--allow-instrument-mismatch`, entries for the other instrument are used if there are no others), restricted to `--science-cartons` for science fibres if given. An sdss5 catalogid in several `sdss_id`s (for example, two objects merged in plan 1.0.0 that are separate again in the new plan) matches several sdss6 catalogids: the entries of the sdss6 catalogid whose `sdss_id` has the sdss5 catalogid with `rank` 1 are preferred, and those of the others are used only if it has no suitable entry. If several entries are still possible, the one with the highest pk is used.
- **Replacement by position.** No fibre is replaced unless `--allow-replacements` is passed, with `--sky-cartons` and/or `--std-cartons`. Skies are not in `sdss_id_flat`. With `--sky-cartons`, each sky fibre is instead assigned to an unused sky from those sdss6db cartons, with the same instrument as the fibre, within `--sky-max-distance` of the original sky. Skies in the same carton as the original one are preferred, then skies in the order of `--sky-cartons`, then the nearest. A target is used only once per design. Standards are handled in the same way with `--std-cartons` and `--std-max-distance`. Without these options, skies and standards are matched like science targets, and those that can't be matched are handled according to `--allow-unmatched`. Robot reach and collisions are not checked for the replacements.
- **Bright neighbours.** Fibres are not assigned to targets in sdss6db cartons of the `ops_bright` program (`ops_bright_neighbors_*`), which are used to avoid bright stars, not to observe them, unless `--allow-bright-neighbours` is passed. This applies to the matching and to the replacement by position, also with `--allow-instrument-mismatch`. Even with `--allow-bright-neighbours`, their `carton_to_target` entries need an instrument to be used (in sdss6db they currently have none).
- **Unmatched fibres.** The copy fails if a catalogid can't be matched, a fibre has no suitable `carton_to_target` entry or no replacement, unless `--allow-unmatched` is passed, in which case those fibres are left unassigned, with a warning and a table of them. A hole missing in sdss6db is always an error.

Only `targetdb.design`, `targetdb.assignment` and, with `--field-id`, `targetdb.design_to_field` are populated, and only with `--priority` or `--cadence` are existing `targetdb.carton_to_target` entries changed (see [below](#overwriting-carton_to_target-entries)): `field` and `design_mode` are not touched. `design_mode_label` is set with `--design-mode`, and the copy fails before inserting anything if that label is not in `targetdb.design_mode`. `run_on` is copied from the sdss5db design; `assignment_hash` is computed from the new assignments as mugatu does (the MD5 hash of their `carton_to_target` pks and hole ids, sorted by hole id), so it is the same for all the copies; `mugatu_version` is left NULL. With `--field-id`, which requires `--robostrategy-plan`, each new design is associated with the `targetdb.field` entry with that field_id and the version of the robostrategy plan, with the same value as `exposure` and `field_exposure`: those given with `--exposure` (one per new design_id, in the same order, without duplicates), or else consecutive values after the largest exposure of the field (from 0 if the field has no designs), so that the new designs are the next exposures of the field. A warning lists the exposures given with `--exposure` that other designs of the field already use. The copy fails before inserting anything if there is no such field, and warns if the field is at a different observatory than the design. Each assignment keeps the instrument of the original fibre. The fibres are matched once, and the design and its assignments are inserted once for each new design_id, so all the copies are identical. With `--new-design-count N` instead of `--new-design-ids`, the design is copied N times, with design_ids from the largest design_id in `targetdb.design` plus one, read in the same transaction as the inserts (also with `--dry-run`, which logs them). All the inserts are done in a single transaction, which fails if any of the new design_ids already exists. After the inserts, the `design_id` sequence is moved past the largest design_id, so that later inserts without an explicit design_id don't collide with the copied designs (`setval` is not transactional; this step is skipped with `--dry-run`).

Before the inserts, also with `--dry-run`, a warning lists the values left NULL that may need to be filled in later: `design_mode_label` without `--design-mode`, `design_version_pk` without `--robostrategy-plan`, and the `design_to_field` entries without `--field-id` (the designs have no field).

### Overwriting `carton_to_target` entries

> [!WARNING]
> `--priority` and `--cadence` **overwrite existing rows** of `targetdb.carton_to_target`. They don't create new entries: the new assignments use the existing `carton_to_target` entries of their targets, and these options change the `priority` and/or `cadence_pk` of those entries in place. The previous values are not kept.
>
> These entries are usually shared with many other designs (in sdss6db, every entry used by an assignment is used by at least 25 designs), whose targets are changed too. For example, the entries of a single design can be used by more than a hundred other designs.

With `--priority` and/or `--cadence`, all the `carton_to_target` entries of the new assignments, including those of the replaced skies and standards, are updated in the same transaction as the inserts, and a warning gives the number of other designs that use them. The copy fails before changing anything if the cadence label is not in `targetdb.cadence`. Run with `--dry-run` first: the changes are rolled back, and the number of other designs affected is logged.

### Output file

A summary table with the number of matched, replaced and unassigned fibres of each category is logged. With `--output`, a Parquet file (Snappy-compressed) with one row per fibre of the original design (the same for all the copies) is written, with the columns:

- `design_id`, `run_on`: the design in sdss5db (the same in all the rows).
- `assignment_pk`, `holeid`, `observatory`, `instrument`, `category`, `catalogid`, `carton`, `ra`, `dec`: the original assignment in sdss5db.
- `status`: `matched` (using `sdss_id_flat`), `replaced` (by position) or `unassigned`.
- `new_catalogid`, `carton_to_target_pk`, `new_carton`, `instrument_c2t` (instrument of the `carton_to_target` entry), `hole_pk`: the new assignment in sdss6db.
- `replacement_distance`: for replaced fibres, the distance in arcsec between the original and the new target.
- `new_ra`, `new_dec`: the `catalogdb.catalog` coordinates of `new_catalogid`, and `new_distance`, their distance in arcsec to (`ra`, `dec`).

Missing values are nulls. The file can be read with, for example, `polars.read_parquet`. It is written once the fibres are matched, before inserting anything, so it is also written if the inserts fail (for example, if a new design_id already exists) and with `--dry-run`.

### Loading a design from a Parquet file

`--input FILE` loads the design and the new assignments of its fibres from a file written with `--output`, instead of reading the design from sdss5db and matching its fibres. Use it to load the result of a dry run, maybe after reviewing or editing it, or to copy the same design again with other design_ids, without matching it again. `DESIGN_ID` and `--sdss5db` are not needed, and the matching options (`--xmatch-plan`, `--allow-unmatched`, `--allow-instrument-mismatch`, `--allow-bright-neighbours`, `--allow-replacements` and the carton and distance options) can't be used. The other options apply as usual: `--new-design-ids` or `--new-design-count`, `--robostrategy-plan`, `--field-id`, `--exposure`, `--design-mode`, `--priority`, `--cadence`, `--dry-run` and `--output`, which can be the same file.

The file must have all the columns above (other columns are ignored) and a single design. The fibres with `status` `matched` or `replaced` are assigned to their `carton_to_target_pk` and `hole_pk`, with their original `instrument`; `unassigned` fibres are skipped. These pks are not matched again, so the file must come from the same sdss6db. The file can be edited, for example with Polars, to unassign fibres or change their assignment; integer columns of any width and Snappy or Zstd compression are accepted. For example, to unassign the replaced skies:

```python
import polars as pl

df = pl.read_parquet("fibres.parquet")
df = df.with_columns(
    status=pl.when(pl.col("category") == "sky")
    .then(pl.lit("unassigned"))
    .otherwise(pl.col("status"))
)
df.write_parquet("fibres_edited.parquet")
```
