# sdss-skies

Tools to find and characterise valid sky positions for SDSS-VI. For now it has one command, `mask`, which computes an all-sky HEALPix mask of the pixels that are valid skies.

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

A pixel is a valid sky if its centre is not within the exclusion radius of any source of the catalogues, as `is_valid_sky` in [`target_selection`](https://github.com/sdss/target_selection/blob/main/src/target_selection/skies.py):

- Every source excludes the fibre radius around it (1 arcsec at APO, 0.654 arcsec at LCO). A mask is for one observatory; compute one per observatory with `--fibre-radius`.
- In a catalogue with a magnitude (or flux) column, sources with `mag <= mag_threshold` also exclude `min_separation + (mag_threshold - mag)^scale_b / scale_a` arcsec around them.
- In a catalogue with a radius column, every source excludes `max(radius, min_separation)` arcsec around it.
- Positions are propagated with the proper motions, if the catalogue has them, to the epoch of the mask (the current date, or `epoch`).

The mask is computed in chunks, the HEALPix cells at `chunk_order` (by default 6, about 0.84 deg²), in parallel. For each chunk, the sources in a cone that contains the chunk and a margin around it (`margin`, 600 arcsec by default) are read from each catalogue.

| Option | Default |
| --- | --- |
| `CONFIG` (positional: the configuration file) | required, unless `--generate-config` |
| `--generate-config` (built-in catalogues, separated by commas; print a configuration and exit) | |
| `-o`, `--output` (output Parquet file) | `output` in the configuration |
| `--fibre-radius` (arcsec, or `APO` or `LCO`) | `fibre_radius` in the configuration, or `APO` |
| `--order`, `--chunk-order` | `order` and `chunk_order` in the configuration, or 17 and 6 |
| `--epoch` (Julian year) | `epoch` in the configuration, or the current date |
| `--chunks` (NESTED indices at the chunk order, separated by commas; compute only these) | all |
| `-j`, `--workers` (chunks computed in parallel) | number of CPUs |
| `--overwrite` (replace the output file) | off |
| `--hats-cache-rows` (rows of HATS partitions kept in memory) | `50000000` |
| `--connect-timeout` (s) | `10` |
| `--debug` (also logs the number of sources and valid pixels of each chunk) | off |

The output is written to `<output>.partial` and renamed when the run finishes.

### Configuration

The configuration is a YAML file with the parameters of the mask, the catalogues, and where they are read from. [`config.example.yaml`](config.example.yaml) has all the options. A minimal one, with the built-in catalogues and parameters of `target_selection`, is:

```yaml
output: skies_apo_o17.parquet
source:
  type: database
  uri: postgresql://sdss_user@localhost:7502/sdss5db
```

`--generate-config` prints to standard output a configuration for the given built-in catalogues, read from the database (edit its `uri`), with all their parameters set to the defaults, as a starting point to change them.

The built-in catalogues are `twomass_psc`, `gaia_dr2_source`, `gaia_dr3_source`, `panstarrs1`, `legacy_survey_dr8`, `tycho2` and `twomass_xsc`. To use only some of them, or change their parameters, list them in `catalogues`; for a built-in catalogue, only the parameters to change are needed. Other catalogues need at least `ra_column` and `dec_column`.

Catalogues can be read from:

- A PostgreSQL database with the `q3c` extension (`type: database`), from the table `<schema>.<name>` or the one in the catalogue's `table`. URIs use the libpq format; passwords not in the URI are read from `~/.pgpass` (or `$PGPASSFILE`).
- HATS collections written by [`hats-rs`](https://github.com/sdss/hats-rs) (`type: hats`), in `<root>/<name>` or the catalogue's `hats_path`. The partitions that overlap each chunk are read, and kept in a cache shared by the workers (see `--hats-cache-rows`). The margin catalogues are not used.
- Parquet files that are not partitioned spatially (`type: parquet`), a file or a directory of files in `<root>/<name>` (or `<root>/<name>.parquet`) or the catalogue's `parquet_path`. Each catalogue is read whole into memory the first time it is needed, so this is meant for catalogues that fit comfortably in memory; use HATS or the database for large ones.

`source` gives the location of all the catalogues, and a catalogue can set its own with `table`, `hats_path` or `parquet_path`, so that, for example, most catalogues are read from the database and one from a Parquet file. The column names are the same for all locations.

### Output

The output is a Parquet file with a row per chunk:

| Column | Type | Description |
| --- | --- | --- |
| `order` | uint8 | HEALPix order of the pixels of the mask (the same in every row). |
| `chunk_order` | uint8 | HEALPix order of the chunks (the same in every row). |
| `chunk` | uint64 | NESTED index of the chunk at `chunk_order`. |
| `n_valid` | uint64 | Number of valid sky pixels in the chunk. |
| `mask` | binary | Bitmap of the `4^(order - chunk_order)` pixels of the chunk in NESTED order, least significant bit first (as `numpy.unpackbits(..., bitorder="little")`); a bit is set if the pixel is a valid sky. Empty if all or none of the pixels are valid. |

The `order` and `chunk_order` columns make each row self-describing, also if the table is copied without the Parquet metadata. The file metadata has, in the `sdss_skies` key, a JSON object with the orders, the fibre radius, the epoch, the margin, the catalogues and their parameters, and whether the mask covers the whole sky (`complete`). At order 17 and with the built-in catalogues, a full-sky mask is about 5–6 GB.

To check if positions are valid skies in Python:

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
