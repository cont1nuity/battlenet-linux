use crate::Error;

/// A Blizzard pipe-separated values table.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bpsv {
    pub columns: Vec<String>,
    pub seqn: Option<u64>,
    pub rows: Vec<Vec<String>>,
}

impl Bpsv {
    pub fn parse(text: &str) -> Result<Bpsv, Error> {
        let mut columns: Vec<String> = Vec::new();
        let mut header_seen = false;
        let mut seqn = None;
        let mut rows: Vec<Vec<String>> = Vec::new();

        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('#') {
                // Only the `## seqn = N` comment carries data; all others are noise.
                if let Some(n) = line.strip_prefix("## seqn = ") {
                    seqn = n.trim().parse::<u64>().ok();
                }
                continue;
            }
            if !header_seen {
                columns = parse_header(line);
                header_seen = true;
                continue;
            }
            let cells: Vec<String> = line.split('|').map(str::to_string).collect();
            if cells.len() != columns.len() {
                return Err(Error::Bpsv(format!(
                    "ragged row: expected {} columns, got {}",
                    columns.len(),
                    cells.len()
                )));
            }
            rows.push(cells);
        }

        if !header_seen {
            return Err(Error::Bpsv("missing header".into()));
        }

        Ok(Bpsv {
            columns,
            seqn,
            rows,
        })
    }

    pub fn column(&self, name: &str) -> Option<usize> {
        self.columns
            .iter()
            .position(|c| c.eq_ignore_ascii_case(name))
    }

    pub fn get<'a>(&'a self, row: usize, name: &str) -> Option<&'a str> {
        let col = self.column(name)?;
        self.rows.get(row)?.get(col).map(String::as_str)
    }
}

fn parse_header(line: &str) -> Vec<String> {
    line.split('|')
        .map(|cell| match cell.split_once('!') {
            Some((name, _)) => name.to_string(),
            None => cell.to_string(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seqn_line_is_parsed() {
        let b = Bpsv::parse("A!STRING:0|B!STRING:0\n## seqn = 42\nx|y\n").unwrap();
        assert_eq!(b.seqn, Some(42));
        assert_eq!(b.columns, vec!["A", "B"]);
        assert_eq!(b.rows, vec![vec!["x", "y"]]);
    }

    #[test]
    fn comments_and_blanks_are_ignored() {
        let text = "# comment\n\nA!S:0|B!S:0\n## seqn = 7\n# another\n\nx|y\n\n";
        let b = Bpsv::parse(text).unwrap();
        assert_eq!(b.seqn, Some(7));
        assert_eq!(b.rows, vec![vec!["x", "y"]]);
    }

    #[test]
    fn ragged_row_is_an_error() {
        let err = Bpsv::parse("A!S:0|B!S:0\nx|y\nz\n").unwrap_err();
        assert!(matches!(err, Error::Bpsv(_)));
    }

    #[test]
    fn column_lookup_is_case_insensitive() {
        let b = Bpsv::parse("Region!STRING:0|BuildId!DEC:4\nus|9922\n").unwrap();
        assert_eq!(b.column("region"), Some(0));
        assert_eq!(b.column("BUILDID"), Some(1));
        assert_eq!(b.column("missing"), None);
        assert_eq!(b.get(0, "REGION"), Some("us"));
        assert_eq!(b.get(1, "Region"), None);
    }

    #[test]
    fn empty_cell_is_empty_string() {
        let b = Bpsv::parse("A!S:0|B!S:0|C!S:0\n||x\n").unwrap();
        assert_eq!(b.get(0, "A"), Some(""));
        assert_eq!(b.get(0, "B"), Some(""));
        assert_eq!(b.get(0, "C"), Some("x"));
    }

    #[test]
    fn missing_header_is_an_error() {
        assert!(Bpsv::parse("").is_err());
        assert!(Bpsv::parse("## seqn = 1\n").is_err());
    }

    #[test]
    fn column_name_is_before_bang() {
        let b = Bpsv::parse("Build Key!HEX:16|Active!DEC:1\nabcd|1\n").unwrap();
        assert_eq!(b.columns, vec!["Build Key", "Active"]);
    }
}
