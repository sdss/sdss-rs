# sdss-yanny-to-parquet

Converts Yanny parameter files (`.par`, also known as FTCL files) to Parquet.

## Usage

```console
sdss-yanny-to-parquet confSummaryF-6417.par
```

writes `confSummaryF-6417.parquet` in the same directory. Several files can be converted at once, for example to a different directory:

```console
sdss-yanny-to-parquet summary_files/*.par --output-dir parquet/ --null -999 --null ""
```

If there are too many files for the command line, use `--file-list` with a file that has the path of a file in each line, or `-` to read the list from the standard input:

```console
find summary_files -name 'confSummaryF-*.par' | sdss-yanny-to-parquet --file-list - --output-dir parquet/
```

Relative paths in the list are relative to the current directory, not to the file with the list. Empty lines and lines that start with `#` are ignored.

| Option | Description |
| --- | --- |
| `-l`, `--file-list <FILE>` | File with a list of Yanny files to convert, one per line, in addition to those given as arguments. Use `-` to read it from the standard input. |
| `-o`, `--output <FILE>` | Parquet file to write. Only valid with a single input file. |
| `-d`, `--output-dir <DIR>` | Directory where to write the Parquet files, with the names of the input files and the extension `.parquet`. It is created if it does not exist. |
| `-s`, `--structure <NAME>` | Convert only this structure (case-insensitive). |
| `--no-structure-name` | Name the columns of the structure `<column>` instead of `<structure>_<column>`. |
| `--keep-case` | Keep the original case of the names, instead of converting them to lowercase. |
| `--header-as-strings` | Write all the header keywords as strings, instead of inferring their types. |
| `--null <VALUE>` | Replace this value with nulls. Can be repeated. See [below](#null-values). |
| `-j`, `--jobs <N>` | Number of files to convert at the same time. Defaults to 1. |
| `--overwrite` | Overwrite the output files if they exist. Otherwise, the conversion fails. |
| `-q`, `--quiet` | Do not output anything, including warnings and errors. |
| `--debug` | Show debug messages, including the files written. |

To convert many files faster, use `--jobs` to convert several at the same time. Reading the files is usually slower than converting them, so the best value depends on the disk more than on the number of cores.

If there are no problems, nothing is output. Warnings and errors are written to the standard error. With `--quiet`, not even those are shown, and the exit status is the only sign that a file could not be converted.

With several input files, if one cannot be converted (for example, because its output file already exists), the error is logged, the other files are still converted, and the exit status is not zero. If two input files would be written to the same output file, like files with the same name in different directories when using `--output-dir`, nothing is converted.

## Output

The file has a row for each row of the structure. The first columns are the header keywords, with the same value in all the rows, followed by the columns of the structure. For example, this file

```text
MJD 61301
observatory APO

typedef enum {
    BOSS,
    APOGEE
} FIBERTYPE;

typedef struct {
    short positionerId;
    FIBERTYPE fiberType;
    float mag[2];
} FIBERMAP;

FIBERMAP 3 APOGEE {14.7 13.5}
FIBERMAP 16 BOSS {20.8 20.5}
```

is converted to

| mjd | observatory | fibermap_positionerid | fibermap_fibertype | fibermap_mag |
| --- | --- | --- | --- | --- |
| 61301 | APO | 3 | APOGEE | [14.7, 13.5] |
| 61301 | APO | 16 | BOSS | [20.8, 20.5] |

### Column names

By default, the columns of the structure are named `<structure>_<column>`, and all the names, including the header keywords, are converted to lowercase. Use `--no-structure-name` to leave out the name of the structure and `--keep-case` to keep the original case.

The conversion fails, without writing any file, if two columns would have the same name. This can happen with `--no-structure-name` if a header keyword and a column have the same name (or names that only differ in case, like `MJD` and `mjd`, unless `--keep-case` is used).

### Types

| Yanny | Parquet |
| --- | --- |
| `short`, `int`, `long` | 16, 32 and 64-bit integers |
| `float`, `double` | 32 and 64-bit floats |
| `char` | String |
| Enumerations | String |
| Arrays (`float mag[5]`, `char names[5][20]`) | List |

- Header keywords do not have a type in Yanny files. They are written as 64-bit integers or floats if their values are valid numbers, and otherwise as strings. Values between double quotes, integers with leading zeros, and integers that do not fit in 64 bits are strings. The type depends only on the value in each file, so a keyword can have different types in different files (for example, a temperature of `14` or `14.8`, or a version `1.6` or `1.6.1`). Use `--header-as-strings` to get the same types in all the files.
- Strings longer than the length of their `char` column are not truncated.
- Multidimensional numerical arrays are not supported.

### Null values

By default, values that indicate missing data are kept. Use `--null <VALUE>` to replace a value with nulls in all the columns, including the header keywords and the elements of the arrays. Repeat the option to replace several values, for example `--null -999 --null nan --null ""`.

Numerical columns are compared as numbers, so `-999` also matches `-999.0`, and `nan` matches NaN values. The other columns, including the header keywords with `--header-as-strings`, must have exactly the same text; `--null ""` replaces empty strings.

### Files with several structures

If the file defines more than one structure, each one is written to its own file, with the name of the structure in lowercase added to the name of the output file: `test.par` is converted to `test_<structure>.parquet`. All the files include the header. With `--structure`, only that structure is written, to the output file without changes in its name.

If the file has a header but no structures, the output has a single row with the header. If a structure has no rows, the output has the columns but no rows, so the values of the header are lost, with a warning.
