# sdss-skies

Tools to find and characterise valid sky positions for SDSS-VI. It has three commands:

- [`mask`](#sdss-skies-mask) computes an all-sky HEALPix mask of the pixels that are valid skies.
- [`create-catalogue`](#sdss-skies-create-catalogue) creates a catalogue of sky positions, a sample of the valid skies of each catalogue, as `create_sky_catalogue` in `target_selection`.
- [`check`](#sdss-skies-check) checks if a sky position is a valid sky, using a mask.

The first two read the catalogues from a database, HATS collections, or Parquet files, as defined in a YAML [configuration](#configuration) file, and process the sky in chunks in parallel.

## Installation

```console
cargo install --git https://github.com/sdss/sdss-rs sdss-skies
```

This installs the `sdss-skies` binary in `~/.cargo/bin`. See the [main README](../../README.md#installing-the-command-line-tools) for how to install a specific version or to a different location.

## `sdss-skies mask`

```console
sdss-skies mask config.yaml --output skies_apo_o17.parquet
sdss-skies mask config.yaml -o skies_lco_o17.parquet --fibre-radius LCO
sdss-skies mask config.yaml -o test.parquet --chunks 10782,14363   # only some chunks
sdss-skies mask --generate-config gaia_dr3_source,tycho2 > config.yaml   # write a configuration
```

A pixel is a valid sky if no source of the catalogues excludes it, following [`target_selection`](https://github.com/sdss/target_selection/blob/main/src/target_selection/skies.py):

- Every source excludes the pixel that contains it.
- In a catalogue with a magnitude (or flux) column, bright sources (`mag <= mag_threshold`) also exclude the pixels that overlap the disc of radius `min_separation + (mag_threshold - mag)^scale_b / scale_a` arcsec around them.
- In a catalogue with a radius column, every source excludes the pixels that overlap the disc of radius `max(radius, min_separation)` arcsec around it. In a catalogue with neither column, every source excludes the pixels that overlap the disc of radius `min_separation`.
- Positions are propagated with the proper motions, if the catalogue has them, to the epoch of the mask (the current date, or `epoch`).

This is the rule of `get_sky_table`, `pixel_rule: overlap` in the configuration (the default). The coverage of the discs is approximate, as with `healpy.query_disc(..., inclusive=True, fact=4)`, so a few pixels near the edge of a disc that do not overlap it may also be excluded. With `pixel_rule: centre`, the rule of `is_valid_sky`, a pixel is not valid if its centre is within the fibre radius of any source (1 arcsec at APO, 0.654 arcsec at LCO; compute a mask per observatory with `--fibre-radius`), or within the disc of a bright source; the pixel that contains a source is not excluded unless its centre is within the fibre radius. The fibre radius is only used with `pixel_rule: centre`.

The mask is computed in chunks, the HEALPix cells at `chunk_order` (by default 6, about 0.84 deg²), in parallel. For each chunk, the sources in a cone that contains the chunk and a margin around it (`margin`, 600 arcsec by default) are read from each catalogue.

| Option | Default |
| --- | --- |
| `CONFIG` (positional: the configuration file) | required, unless `--generate-config` |
| `--generate-config` (built-in catalogues, separated by commas; print a configuration and exit) | |
| `-o`, `--output` (output Parquet file) | `output` in the configuration |
| `--fibre-radius` (arcsec, or `APO` or `LCO`; only used with `pixel_rule: centre`) | `fibre_radius` in the configuration, or `APO` |
| `--order`, `--chunk-order` | `order` and `chunk_order` in the configuration, or 17 and 6 |
| `--epoch` (Julian year) | `epoch` in the configuration, or the current date |
| `--chunks` (NESTED indices at the chunk order, separated by commas; compute only these) | all |
| `-j`, `--workers` (chunks computed in parallel) | number of CPUs |
| `--row-group-size` (chunks per row group of the output file) | `row_group_size` in the configuration, or 8 (64 for `create-catalogue`) |
| `--overwrite` (replace the output file) | off |
| `--hats-cache-rows` (rows of HATS partitions kept in memory) | `50000000` |
| `--connect-timeout` (s) | `10` |
| `--debug` (also logs the number of sources and valid pixels of each chunk) | off |

The output is written to `<output>.partial` and renamed when the run finishes.

### Configuration

The configuration is a YAML file with the parameters of the mask (or of the sky catalogue), the catalogues, and where they are read from. [`mask.example.yaml`](mask.example.yaml) has all the options. A minimal one, with the built-in catalogues and parameters of `target_selection`, is:

```yaml
output: skies_apo_o17.parquet
source:
  type: database
  uri: postgresql://sdss_user@localhost:7502/sdss5db
```

`--generate-config` prints to standard output a configuration for the command and the given built-in catalogues, read from the database (edit its `uri`), with all their parameters set to the defaults, as a starting point to change them.

The built-in catalogues are `twomass_psc`, `gaia_dr2_source`, `gaia_dr3_source`, `panstarrs1`, `legacy_survey_dr8`, `tycho2` and `twomass_xsc`. To use only some of them, or change their parameters, list them in `catalogues`; for a built-in catalogue, only the parameters to change are needed. Other catalogues need at least `ra_column` and `dec_column`. A catalogue can also have an `alias`, its name in the columns of the sky catalogue (the mask does not use it).

Catalogues can be read from:

- A PostgreSQL database with the `q3c` extension (`type: database`), from the table `<schema>.<name>` or the one in the catalogue's `table`. URIs use the libpq format; passwords not in the URI are read from `~/.pgpass` (or `$PGPASSFILE`).
- HATS collections written by [`hats-rs`](https://github.com/sdss/hats-rs) (`type: hats`), in `<root>/<name>` or the catalogue's `hats_path`. The partitions that overlap each chunk are read, and kept in a cache shared by the workers (see `--hats-cache-rows`). The margin catalogues are not used.
- Parquet files that are not partitioned spatially (`type: parquet`), a file or a directory of files in `<root>/<name>` (or `<root>/<name>.parquet`) or the catalogue's `parquet_path`. Each catalogue is read whole into memory the first time it is needed, so this is meant for catalogues that fit comfortably in memory; use HATS or the database for large ones.

`source` gives the location of all the catalogues, and a catalogue can set its own with `table`, `hats_path` or `parquet_path`, so that, for example, most catalogues are read from the database and one from a Parquet file. The column names are the same for all locations.

### Mask output

The output is a Parquet file with a row per chunk:

| Column | Type | Description |
| --- | --- | --- |
| `order` | uint8 | HEALPix order of the pixels of the mask (the same in every row). |
| `chunk_order` | uint8 | HEALPix order of the chunks (the same in every row). |
| `chunk` | uint64 | NESTED index of the chunk at `chunk_order`. |
| `n_valid` | uint64 | Number of valid sky pixels in the chunk. |
| `mask` | binary | Bitmap of the `4^(order - chunk_order)` pixels of the chunk in NESTED order, least significant bit first (as `numpy.unpackbits(..., bitorder="little")`); a bit is set if the pixel is a valid sky. Empty if all or none of the pixels are valid. |

The `order` and `chunk_order` columns make each row self-describing, also if the table is copied without the Parquet metadata. The file metadata has, in the `sdss_skies` key, a JSON object with the orders, the pixel rule, the fibre radius, the epoch, the margin, the catalogues and their parameters, and whether the mask covers the whole sky (`complete`). At order 17 and with the built-in catalogues, a full-sky mask is about 5–6 GB.

To check if a position is a valid sky, use [`sdss-skies check`](#sdss-skies-check) or the [Rust library](#rust-library). To check positions in Python:

```python
import json

import numpy
import pyarrow.compute as pc
import pyarrow.parquet as pq
from cdshealpix.nested import lonlat_to_healpix
from astropy import units as u


def is_valid_sky(path, ra, dec):
    """Checks if positions (in degrees) are valid skies in an sdss-skies mask."""

    table = pq.read_table(path)
    meta = json.loads(table.schema.metadata[b"sdss_skies"])
    order, chunk_order = meta["order"], meta["chunk_order"]
    shift = 2 * (order - chunk_order)

    pixels = lonlat_to_healpix(numpy.atleast_1d(ra) * u.deg, numpy.atleast_1d(dec) * u.deg, order)
    pixels = pixels.astype(numpy.uint64)
    chunks = pixels >> numpy.uint64(shift)

    valid = numpy.zeros(len(pixels), dtype=bool)
    for chunk in numpy.unique(chunks):
        rows = table.filter(pc.field("chunk") == int(chunk))
        if rows.num_rows == 0:
            continue  # Chunk not in the mask (computed with --chunks).
        n_valid = rows["n_valid"][0].as_py()
        mask = rows["mask"][0].as_py()
        sel = chunks == chunk
        if len(mask) == 0:
            valid[sel] = n_valid > 0  # All or none of the pixels are valid.
        else:
            bits = numpy.frombuffer(mask, dtype=numpy.uint8)
            index = pixels[sel] - (chunk << numpy.uint64(shift))
            valid[sel] = (bits[index // 8] >> (index % 8).astype(numpy.uint8)) & 1 == 1

    return valid
```

## `sdss-skies check`

```console
sdss-skies check skies_apo_o17.parquet 45.5 -30.2
```

Checks if a position (right ascension and declination, ICRS, in degrees) is a valid sky, using a mask computed with [`sdss-skies mask`](#sdss-skies-mask). It prints `true` to standard output if the pixel of the mask that contains the position is a valid sky, and `false` if it is not; the exit code is 0 in both cases. If the mask does not cover the position, because it was computed only for some chunks (`--chunks`), or if the mask cannot be read, it fails with a non-zero exit code. Only the chunk that contains the position is read, not the whole mask.

### Rust library

The crate is also a library, with which other crates can check positions:

```toml
[dependencies]
sdss-skies = { git = "https://github.com/sdss/sdss-rs" }
```

```rust
use sdss_skies::SkyMask;

let mut mask = SkyMask::open("skies_apo_o17.parquet")?;
let valid = mask.is_valid(45.5, -30.2)?; // Some(true), Some(false), or None if not covered
```

`SkyMask` keeps the last chunk read in memory, so to check many positions sort them by HEALPix pixel, or group them by region.

## `sdss-skies create-catalogue`

```console
sdss-skies create-catalogue catalogue.yaml --output skies.parquet
sdss-skies create-catalogue catalogue.yaml -o test.parquet --chunks 7206 --seed 42   # only one chunk
sdss-skies create-catalogue --generate-config twomass_psc,gaia_dr3_source > catalogue.yaml
```

This replaces [`create_sky_catalogue`](https://github.com/sdss/target_selection/blob/main/src/target_selection/skies.py) in `target_selection`, which calls `get_sky_table` once for each catalogue and then merges the results. Here all the catalogues are processed together, chunk by chunk, and the result is a single table. [`catalogue.example.yaml`](catalogue.example.yaml) has the catalogues and parameters of `create_sky_catalogue`, and the column names of `catalogdb.skies_v2`.

The sky candidates are the centres of the HEALPix pixels at `order` (by default 15, nside 32768). A candidate is a valid sky for a catalogue with the same rules as the mask, following `pixel_rule`: by default, it does not contain a source and does not overlap the disc of a bright source, as in `get_sky_table`. The sky is processed in chunks at `chunk_order` (by default 5, nside 32), each split in sampling pixels at `sampling.order` (by default 8, nside 256). In each sampling pixel, `n_skies / 4^(sampling.order - chunk_order)` skies (32 by default) are selected for each catalogue:

1. If there is a `reference` catalogue (`twomass_psc` in `create_sky_catalogue`) and this is not it, the skies selected for the reference that are valid in both catalogues. The reference is processed first.
2. Up to the quota, a random sample, without replacement, of the other valid candidates, with probabilities proportional to the distance to the nearest source of the catalogue (`sep_neighbour`, capped at the margin).
3. If there are not enough valid candidates, the invalid candidates farthest from their nearest source.

The options are the same as for `mask`, plus `--seed`, the seed of the random sample (`sampling.seed` in the configuration; random if not set). The seed used is stored in the metadata, and the same seed and configuration give the same catalogue. The output is written to `<output>.partial` and renamed when the run finishes.

Some differences from `get_sky_table`:

- The sources around each chunk, within the margin, are used, and positions are propagated with the proper motions to the epoch. `get_sky_table` uses only the sources inside each tile, without proper motions.
- For a catalogue other than the reference, only the skies missing after step 1 are sampled, and the random sample is without replacement, so there are exactly 32 skies per sampling pixel and catalogue if there are enough candidates.
- The flags and distances of every catalogue are computed for every sky in the output. In the merged table of `create_sky_catalogue` they are null (or false) for a catalogue that did not select that sky.

### Configuration of the sampling

The configuration is the same as for the mask (see [Configuration](#configuration)), with other defaults for `order` (15) and `chunk_order` (5), and a `sampling` section:

```yaml
sampling:
  order: 8                # HEALPix order of the sampling pixels
  n_skies: 2048           # skies per chunk and catalogue
  reference: twomass_psc  # optional; no reference if not set
  seed: 42                # optional; random if not set
```

### Sky catalogue output

The output is a Parquet file with a row for each sky selected for any catalogue, ordered by pixel:

| Column | Type | Description |
| --- | --- | --- |
| `pix_<nside>` | int64 | NESTED index of the pixel at `order` (`pix_32768` by default). |
| `ra`, `dec` | double | Coordinates of the pixel centre, in degrees. |
| `tile_<nside>` | int64 | NESTED index of the chunk at `chunk_order` (`tile_32` by default). |
| `down_pix` | int64 | NESTED index of the sampling pixel at `sampling.order`. |
| `valid_<alias>` | boolean | The sky is not within the exclusion radius of any source of the catalogue. |
| `selected_<alias>` | boolean | The sky was selected for the catalogue. |
| `sep_neighbour_<alias>` | float, nullable | Distance to the nearest source of the catalogue, in arcsec; null if there is none within the margin. |
| `mag_neighbour_<alias>` | float, nullable | Magnitude of the nearest source (converted from flux if needed); only for catalogues with a magnitude column. |

`<alias>` is the `alias` of the catalogue, or its name. The file metadata has, in the `sdss_skies` key, a JSON object with the orders, the sampling parameters (including the seed), the pixel rule, the fibre radius, the epoch, the margin, and the catalogues and their parameters.

A chunk with many sources (for example, about 1.7 million in the cone of a chunk in the Galactic bulge) needs a few hundred MB of memory per worker; use fewer workers (`-j`) if needed.
