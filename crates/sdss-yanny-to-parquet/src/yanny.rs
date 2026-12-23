//! Reader of Yanny (also known as FTCL) parameter files.
//!
//! It follows the `yanny` class in [pydl], with these differences:
//!
//! - A `#` starts a comment anywhere outside double quotes. pydl only removes the text
//!   after the last `#` of the line.
//! - Double quotes around the whole value of a header keyword are removed.
//! - Closing braces are allowed in quoted strings inside arrays.
//! - Strings longer than the length of their `char` column are not truncated.
//! - Arrays with a wrong number of elements are always an error, and numerical arrays
//!   without a length (`float mag[]`) are allowed.
//!
//! [pydl]: https://github.com/weaverba137/pydl/blob/main/pydl/pydlutils/yanny.py

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use anyhow::{Context, anyhow, bail};

/// The contents of a Yanny file.
#[derive(Debug, Default)]
pub struct Yanny {
    /// Header keywords, in the order in which they first appear.
    pub header: Vec<Keyword>,
    /// Structures, in the order in which they are defined.
    pub tables: Vec<Table>,
    /// Problems found in the file that do not prevent reading it.
    pub warnings: Vec<String>,
}

/// A keyword/value pair of the header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keyword {
    pub name: String,
    pub value: String,
    /// Whether the value was between double quotes, which are not part of `value`.
    pub quoted: bool,
}

/// A structure and its rows.
#[derive(Debug)]
pub struct Table {
    /// Name of the structure, as written in its definition.
    pub name: String,
    pub columns: Vec<Column>,
    pub n_rows: usize,
}

/// A column of a structure.
#[derive(Debug)]
pub struct Column {
    pub name: String,
    /// The values of all the rows. Arrays are stored one after the other.
    pub values: Values,
    /// Number of elements of the array in each row, or `None` if it is not an array.
    pub lengths: Option<Vec<usize>>,
    /// Number of elements that arrays must have, if defined.
    array_length: Option<usize>,
    /// Valid values, for enumerations.
    enumeration: Option<Vec<String>>,
}

/// The values of a column.
#[derive(Debug, Clone, PartialEq)]
pub enum Values {
    Short(Vec<i16>),
    Int(Vec<i32>),
    Long(Vec<i64>),
    Float(Vec<f32>),
    Double(Vec<f64>),
    String(Vec<String>),
}

impl Values {
    fn push(&mut self, value: &str) -> anyhow::Result<()> {
        fn parse<T: FromStr>(value: &str, name: &str) -> anyhow::Result<T> {
            value
                .parse()
                .map_err(|_| anyhow!("invalid {name} value {value:?}"))
        }
        match self {
            Self::Short(values) => values.push(parse(value, "short")?),
            Self::Int(values) => values.push(parse(value, "int")?),
            Self::Long(values) => values.push(parse(value, "long")?),
            Self::Float(values) => values.push(parse(value, "float")?),
            Self::Double(values) => values.push(parse(value, "double")?),
            Self::String(values) => values.push(value.to_owned()),
        }
        Ok(())
    }
}

impl Column {
    /// Creates a column from the definition of a member of a structure, without the
    /// semicolon (for example, `float mag[5]`).
    fn parse(definition: &str, enums: &HashMap<String, Vec<String>>) -> anyhow::Result<Self> {
        let invalid = || anyhow!("invalid column definition {definition:?}");

        // name<5> is an archaic notation for name[5].
        let normalised = definition.replace('<', "[").replace('>', "]");
        let (kind, rest) = normalised
            .trim()
            .split_once(char::is_whitespace)
            .ok_or_else(invalid)?;
        let (name, mut rest) = match rest.find('[') {
            Some(start) => rest.split_at(start),
            None => (rest, ""),
        };
        let name = name.trim();
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(invalid());
        }

        let mut dimensions = Vec::new();
        while !rest.is_empty() {
            let (length, tail) = rest
                .strip_prefix('[')
                .and_then(|rest| rest.split_once(']'))
                .ok_or_else(invalid)?;
            dimensions.push(match length.trim() {
                "" => None,
                length => Some(length.parse::<usize>().map_err(|_| invalid())?),
            });
            rest = tail.trim_start();
        }

        let mut enumeration = None;
        let values = match kind {
            "short" => Values::Short(Vec::new()),
            "int" => Values::Int(Vec::new()),
            "long" => Values::Long(Vec::new()),
            "float" => Values::Float(Vec::new()),
            "double" => Values::Double(Vec::new()),
            "char" => {
                // The last dimension is the length of the string.
                dimensions.pop();
                Values::String(Vec::new())
            }
            _ => {
                let members = enums
                    .get(&kind.to_uppercase())
                    .ok_or_else(|| anyhow!("unknown type {kind:?} of column {name:?}"))?;
                enumeration = Some(members.clone());
                Values::String(Vec::new())
            }
        };
        if dimensions.len() > 1 {
            bail!("column {name:?} is a multidimensional array, which is not supported");
        }

        Ok(Self {
            name: name.to_owned(),
            values,
            lengths: dimensions.first().map(|_| Vec::new()),
            array_length: dimensions.first().copied().flatten(),
            enumeration,
        })
    }

    /// Adds the value of a row.
    fn push(&mut self, token: Token<'_>) -> anyhow::Result<()> {
        let Some(lengths) = self.lengths.as_mut() else {
            return self.values.push(token.scalar());
        };
        let elements = token.elements()?;
        if let Some(expected) = self.array_length
            && elements.len() != expected
        {
            bail!(
                "expected an array of {expected} elements but found {}",
                elements.len()
            );
        }
        for element in &elements {
            self.values.push(element)?;
        }
        lengths.push(elements.len());
        Ok(())
    }

    /// Returns a warning if there are values that are not in the enumeration of the column.
    fn check_enumeration(&self) -> Option<String> {
        let (Some(members), Values::String(values)) = (&self.enumeration, &self.values) else {
            return None;
        };
        let members: HashSet<_> = members.iter().collect();
        let unknown = values.iter().filter(|value| !members.contains(value));
        let value = unknown.clone().next()?;
        Some(format!(
            "column {} has {} values that are not in its enumeration, for example {value:?}",
            self.name,
            unknown.count()
        ))
    }
}

/// A value in a row of a structure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Token<'a> {
    /// A word, or the contents of a quoted string.
    Text(&'a str),
    /// The contents of an array, without the outer braces.
    Braces(&'a str),
}

impl<'a> Token<'a> {
    /// Removes the first token of a text, and returns it and the rest of the text. The
    /// text must not be empty or start with a space.
    fn split(text: &'a str) -> anyhow::Result<(Self, &'a str)> {
        let (token, rest) = if let Some(quoted) = text.strip_prefix('"') {
            let (value, rest) = quoted
                .split_once('"')
                .context("missing closing double quote")?;
            (Self::Text(value), rest)
        } else if let Some(inner) = text.strip_prefix('{') {
            let end = closing_brace(inner).context("missing closing brace")?;
            (
                Self::Braces(inner[..end].trim()),
                &inner[end + 1..],
            )
        } else {
            let end = text.find(char::is_whitespace).unwrap_or(text.len());
            (Self::Text(&text[..end]), &text[end..])
        };
        Ok((token, rest.trim_start()))
    }

    /// The token as a single value. `{}` and `{{}}` are empty strings.
    fn scalar(self) -> &'a str {
        match self {
            Self::Text(value) => value,
            Self::Braces(inner) if is_empty_braces(inner) => "",
            Self::Braces(inner) => inner,
        }
    }

    /// The token as the elements of an array. A value without braces is an array with a
    /// single element.
    fn elements(self) -> anyhow::Result<Vec<&'a str>> {
        let mut rest = match self {
            Self::Text(value) => return Ok(vec![value]),
            Self::Braces(inner) => inner,
        };
        let mut elements = Vec::new();
        while !rest.is_empty() {
            let (token, tail) = Token::split(rest)?;
            match token {
                Self::Braces(inner) if !inner.is_empty() => {
                    bail!("nested arrays are not supported")
                }
                token => elements.push(token.scalar()),
            }
            rest = tail;
        }
        Ok(elements)
    }
}

/// Position of the brace that closes an array, given the text after the opening one.
/// Braces in quoted strings are ignored.
fn closing_brace(text: &str) -> Option<usize> {
    let mut depth = 1;
    let mut start = 0;
    while let Some(offset) = text[start..].find(['"', '{', '}']) {
        let position = start + offset;
        start = position + 1;
        match text.as_bytes()[position] {
            b'"' => start += text[start..].find('"').map_or(0, |end| end + 1),
            b'{' => depth += 1,
            _ => depth -= 1,
        }
        if depth == 0 {
            return Some(position);
        }
    }
    None
}

/// Whether a text is a pair of braces with nothing inside.
fn is_empty_braces(text: &str) -> bool {
    text.strip_prefix('{')
        .and_then(|text| text.strip_suffix('}'))
        .is_some_and(|text| text.trim().is_empty())
}

/// Removes the comment at the end of a line, if any. A `#` between double quotes does not
/// start a comment; a double quote that is not closed is a normal character.
fn strip_comment(line: &str) -> &str {
    let mut start = 0;
    while let Some(offset) = line[start..].find(['"', '#']) {
        let position = start + offset;
        if line.as_bytes()[position] == b'#' {
            return &line[..position];
        }
        start = position + 1;
        start += line[start..].find('"').map_or(0, |end| end + 1);
    }
    line
}

/// A line, after joining the lines that end with a backslash with the following ones, and
/// its number in the file.
type Line = (usize, String);

/// Splits the text in lines, without comments, empty lines, or spaces around them.
fn logical_lines(text: &str) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut pending: Option<Line> = None;
    let mut finish = |(number, line): Line| {
        let line = strip_comment(&line).trim();
        if !line.is_empty() {
            lines.push((number, line.to_owned()));
        }
    };
    for (index, line) in text.lines().enumerate() {
        let (number, mut joined) = pending.take().unwrap_or((index + 1, String::new()));
        if let Some(line) = line.trim_end().strip_suffix('\\') {
            joined.push_str(line);
            joined.push(' ');
            pending = Some((number, joined));
        } else {
            joined.push_str(line);
            finish((number, joined));
        }
    }
    if let Some(line) = pending {
        finish(line);
    }
    lines
}

/// A `typedef` statement.
struct Typedef {
    line: usize,
    /// Type of the definition: `struct` or `enum`.
    kind: String,
    name: String,
    /// Text between the braces.
    body: String,
}

impl Typedef {
    /// Parses a statement, without the final semicolon.
    fn parse(line: usize, statement: &str) -> anyhow::Result<Self> {
        let parts = || {
            let (start, rest) = statement.split_once('{')?;
            let (body, name) = rest.split_once('}')?;
            let kind = start.split_whitespace().nth(1)?;
            let name = name.trim();
            let valid = !name.is_empty() && !name.contains(char::is_whitespace);
            valid.then(|| Self {
                line,
                kind: kind.to_owned(),
                name: name.to_owned(),
                body: body.to_owned(),
            })
        };
        parts().context("invalid typedef")
    }
}

/// Separates the `typedef` statements, which can use several lines, from the other lines.
fn split_typedefs(lines: Vec<Line>) -> anyhow::Result<(Vec<Typedef>, Vec<Line>)> {
    let mut typedefs = Vec::new();
    let mut others = Vec::new();
    let mut lines = lines.into_iter();
    while let Some((number, line)) = lines.next() {
        if line.split(|c: char| c.is_whitespace() || c == '{').next() != Some("typedef") {
            others.push((number, line));
            continue;
        }
        let mut statement = line;
        // The statement ends in the first semicolon after the closing brace.
        let end = loop {
            let brace = statement.find('}');
            if let Some(end) =
                brace.and_then(|brace| statement[brace..].find(';').map(|end| brace + end))
            {
                break end;
            }
            let (_, next) = lines
                .next()
                .with_context(|| format!("line {number}: the typedef is not closed"))?;
            statement.push(' ');
            statement.push_str(&next);
        };
        typedefs.push(
            Typedef::parse(number, &statement[..end]).with_context(|| format!("line {number}"))?,
        );
        let rest = statement[end + 1..].trim();
        if !rest.is_empty() {
            others.push((number, rest.to_owned()));
        }
    }
    Ok((typedefs, others))
}

impl Table {
    fn parse(typedef: &Typedef, enums: &HashMap<String, Vec<String>>) -> anyhow::Result<Self> {
        let columns = typedef
            .body
            .split(';')
            .filter(|definition| !definition.trim().is_empty())
            .map(|definition| Column::parse(definition.trim(), enums))
            .collect::<anyhow::Result<Vec<_>>>()?;
        if columns.is_empty() {
            bail!("the structure has no columns");
        }
        let mut names = HashSet::new();
        if let Some(column) = columns.iter().find(|c| !names.insert(&c.name)) {
            bail!("column {:?} is repeated", column.name);
        }
        Ok(Self {
            name: typedef.name.clone(),
            columns,
            n_rows: 0,
        })
    }

    /// Adds a row from the text after the name of the structure.
    fn push(&mut self, mut row: &str) -> anyhow::Result<()> {
        let n_columns = self.columns.len();
        for (index, column) in self.columns.iter_mut().enumerate() {
            if row.is_empty() {
                bail!("expected {n_columns} values but found {index}");
            }
            row = Token::split(row)
                .and_then(|(token, rest)| column.push(token).map(|()| rest))
                .with_context(|| format!("column {:?}", column.name))?;
        }
        if !row.is_empty() {
            bail!("unexpected text {row:?} after the last column");
        }
        self.n_rows += 1;
        Ok(())
    }
}

impl Keyword {
    fn new(name: &str, value: &str) -> Self {
        let unquoted = value
            .strip_prefix('"')
            .and_then(|value| value.strip_suffix('"'))
            .filter(|value| !value.contains('"'));
        Self {
            name: name.to_owned(),
            value: unquoted.unwrap_or(value).to_owned(),
            quoted: unquoted.is_some(),
        }
    }
}

impl Yanny {
    /// Parses the contents of a Yanny file.
    pub fn parse(text: &str) -> anyhow::Result<Self> {
        let (typedefs, lines) = split_typedefs(logical_lines(text))?;

        let mut enums = HashMap::new();
        for typedef in typedefs.iter().filter(|typedef| typedef.kind == "enum") {
            let members = typedef.body.split(',').map(|m| m.trim().to_owned());
            enums.insert(
                typedef.name.to_uppercase(),
                members.filter(|m| !m.is_empty()).collect(),
            );
        }

        let mut yanny = Self::default();
        let mut table_index = HashMap::new();
        for typedef in typedefs.iter().filter(|typedef| typedef.kind != "enum") {
            let context = || {
                format!(
                    "line {}: typedef of {:?}",
                    typedef.line, typedef.name
                )
            };
            if typedef.kind != "struct" {
                return Err(anyhow!("unknown type {:?}", typedef.kind)).with_context(context);
            }
            let table = Table::parse(typedef, &enums).with_context(context)?;
            // The names of the structures are case-insensitive.
            if table_index
                .insert(table.name.to_uppercase(), yanny.tables.len())
                .is_some()
            {
                return Err(anyhow!("the structure is already defined")).with_context(context);
            }
            yanny.tables.push(table);
        }

        let mut keyword_index: HashMap<String, usize> = HashMap::new();
        for (number, line) in &lines {
            let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let rest = rest.trim_start();
            if let Some(&index) = table_index.get(&name.to_uppercase()) {
                let table = &mut yanny.tables[index];
                table
                    .push(rest)
                    .with_context(|| format!("line {number}: structure {:?}", table.name))?;
                continue;
            }
            let keyword = Keyword::new(name, rest);
            if let Some(&index) = keyword_index.get(name) {
                yanny.warnings.push(format!(
                    "keyword {name} is repeated; using the value in line {number}"
                ));
                yanny.header[index] = keyword;
            } else {
                keyword_index.insert(name.to_owned(), yanny.header.len());
                yanny.header.push(keyword);
            }
        }

        let columns = yanny.tables.iter().flat_map(|table| &table.columns);
        yanny
            .warnings
            .extend(columns.filter_map(Column::check_enumeration));
        Ok(yanny)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn keyword(name: &str, value: &str, quoted: bool) -> Keyword {
        Keyword {
            name: name.to_owned(),
            value: value.to_owned(),
            quoted,
        }
    }

    fn strings(values: &[&str]) -> Values {
        Values::String(values.iter().map(|&v| v.to_owned()).collect())
    }

    /// Parses a file with a structure `T` and returns its columns.
    fn columns(definition: &str, rows: &str) -> anyhow::Result<Vec<Column>> {
        let text = format!("typedef struct {{ {definition} }} T;\n{rows}\n");
        Ok(Yanny::parse(&text)?.tables.remove(0).columns)
    }

    fn error(definition: &str, rows: &str) -> String {
        format!("{:#}", columns(definition, rows).unwrap_err())
    }

    #[test]
    fn header() {
        let yanny = Yanny::parse(
            "#%yanny\n\nMJD 61301   # A \"comment\" # with marks\r\n  run zeta 3\n\
             empty\nnote \"a # b\" # c\ntwo \"a\" \"b\"\nsize 5\" wide # c\nMJD 61302\n",
        )
        .unwrap();
        assert!(yanny.tables.is_empty());
        assert_eq!(
            yanny.header,
            [
                keyword("MJD", "61302", false),
                keyword("run", "zeta 3", false),
                keyword("empty", "", false),
                keyword("note", "a # b", true),
                keyword("two", "\"a\" \"b\"", false),
                keyword("size", "5\" wide", false),
            ]
        );
    }

    #[test]
    fn types() {
        let columns = columns(
            "short a; int b; long c; float d; double e; char f[4]; char g; char h[]; char i<3>;",
            "T -1 2 27021603102309277 1.5 -9e-3 \"x y\" z too_long {}\n\
             t 1 +2 3 nan inf \"\" {{}} { a b } w",
        )
        .unwrap();
        assert_eq!(columns[0].values, Values::Short(vec![-1, 1]));
        assert_eq!(columns[1].values, Values::Int(vec![2, 2]));
        assert_eq!(
            columns[2].values,
            Values::Long(vec![27021603102309277, 3])
        );
        let Values::Float(d) = &columns[3].values else {
            panic!("not a float");
        };
        assert!(d[0] == 1.5 && d[1].is_nan());
        assert_eq!(
            columns[4].values,
            Values::Double(vec![-9e-3, f64::INFINITY])
        );
        assert_eq!(columns[5].values, strings(&["x y", ""]));
        assert_eq!(columns[6].values, strings(&["z", ""]));
        assert_eq!(columns[7].values, strings(&["too_long", "a b"]));
        assert_eq!(columns[8].values, strings(&["", "w"]));
        assert!(columns.iter().all(|column| column.lengths.is_none()));
    }

    #[test]
    fn arrays() {
        let columns = columns(
            "float a[2]; char b[3][]; int c[]; int d<1>;",
            "T {1 2} {x \"y } z\" \"\"} {} 5\nT { 3  4 } \\\n {\"#\" {} w} {1 2 3} {6}",
        )
        .unwrap();
        assert_eq!(
            columns[0].values,
            Values::Float(vec![1., 2., 3., 4.])
        );
        assert_eq!(columns[0].lengths, Some(vec![2, 2]));
        assert_eq!(
            columns[1].values,
            strings(&["x", "y } z", "", "#", "", "w"])
        );
        assert_eq!(columns[2].values, Values::Int(vec![1, 2, 3]));
        assert_eq!(columns[2].lengths, Some(vec![0, 3]));
        assert_eq!(columns[3].values, Values::Int(vec![5, 6]));
    }

    #[test]
    fn typedefs_can_follow_the_rows_and_have_comments() {
        let yanny = Yanny::parse(
            "B 1 {ON ON}\ntypedef struct {\n  int x; # A } comment; with {marks}\n\
             State s [2];\n} b; key value\ntypedef enum { ON, OFF } STATE;\nb 2 {OFF ON}\n",
        )
        .unwrap();
        assert_eq!(yanny.header, [keyword("key", "value", false)]);
        assert_eq!(yanny.tables[0].name, "b");
        assert_eq!(yanny.tables[0].n_rows, 2);
        assert_eq!(
            yanny.tables[0].columns[1].values,
            strings(&["ON", "ON", "OFF", "ON"])
        );
    }

    #[test]
    fn invalid_rows() {
        assert!(error("int a; int b;", "T 1").contains("line 2: structure \"T\""));
        assert!(error("int a; int b;", "T 1").contains("expected 2 values but found 1"));
        assert!(error("int a;", "T 1 2").contains("unexpected text \"2\""));
        assert!(error("int a;", "T x").contains("column \"a\": invalid int value \"x\""));
        assert!(error("short a;", "T 40000").contains("invalid short value"));
        assert!(error("int a[3];", "T {1 2}").contains("expected an array of 3 elements"));
        assert!(error("int a[2];", "T {{1 2} {3 4}}").contains("nested arrays"));
        assert!(error("int a[2];", "T {1 2").contains("missing closing brace"));
        assert!(error("char a[2];", "T \"x").contains("missing closing double quote"));
    }

    #[test]
    fn invalid_definitions() {
        assert!(error("STATE a;", "").contains("unknown type \"STATE\""));
        assert!(error("float a[2][3];", "").contains("multidimensional"));
        assert!(error("float;", "").contains("invalid column definition"));
        assert!(error("float a[2;", "").contains("invalid column definition"));
        assert!(error("int a; int a;", "").contains("repeated"));
        assert!(error("", "").contains("no columns"));
        let parse = |text| format!("{:#}", Yanny::parse(text).unwrap_err());
        assert!(parse("typedef struct {\nint a;\n").contains("line 1: the typedef is not closed"));
        assert!(parse("typedef struct { int a; };").contains("invalid typedef"));
        assert!(parse("typedef union { int a; } T;").contains("unknown type \"union\""));
        assert!(
            parse("typedef struct {int a;} T; \n typedef struct {int a;} t;")
                .contains("already defined")
        );
    }
}
