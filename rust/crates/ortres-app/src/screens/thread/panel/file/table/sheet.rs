//! The cells of a CSV or TSV file and the order they are shown in.

use std::cmp::Ordering;

use ortres_shared::delimited_preview::{DelimitedPreviewLimits, parse_delimited_preview};

pub const MOST_COLUMNS: usize = 1_024;
const MOST_ROWS: usize = 500_000;
const LONGEST_CELL: usize = 2_000;
/// Rows that are measured for the width of a column.
const MEASURED: usize = 200;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Sheet {
    pub header: Vec<String>,
    pub rows: Vec<Vec<String>>,
    pub columns: usize,
    pub cut_columns: bool,
    pub cut_rows: bool,
    pub bytes: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sort {
    pub column: usize,
    pub descending: bool,
}

impl Sort {
    /// What a click on the head of `column` does: up, down, then the order of the file.
    pub fn next(held: Option<Self>, column: usize) -> Option<Self> {
        match held.filter(|sort| sort.column == column) {
            None => Some(Self {
                column,
                descending: false,
            }),
            Some(sort) if !sort.descending => Some(Self {
                column,
                descending: true,
            }),
            Some(_) => None,
        }
    }
}

enum Key {
    Number(f64),
    Text(String),
    Empty,
}

impl Key {
    fn of(cell: &str) -> Self {
        let cell = cell.trim();
        if cell.is_empty() {
            return Self::Empty;
        }
        match cell.parse::<f64>() {
            Ok(number) if number.is_finite() => Self::Number(number),
            _ => Self::Text(cell.to_lowercase()),
        }
    }

    /// Numbers before text. An empty cell is no value, so it stays last in both directions.
    fn compare(&self, other: &Self, descending: bool) -> Ordering {
        let order = match (self, other) {
            (Self::Empty, Self::Empty) => return Ordering::Equal,
            (Self::Empty, _) => return Ordering::Greater,
            (_, Self::Empty) => return Ordering::Less,
            (Self::Number(left), Self::Number(right)) => left.total_cmp(right),
            (Self::Number(_), Self::Text(_)) => Ordering::Less,
            (Self::Text(_), Self::Number(_)) => Ordering::Greater,
            (Self::Text(left), Self::Text(right)) => left.cmp(right),
        };
        if descending { order.reverse() } else { order }
    }
}

impl Sheet {
    /// Slow for a large file: never call it while drawing.
    pub fn read(text: &str, delimiter: char) -> Self {
        let limits = DelimitedPreviewLimits {
            // One more, to know whether something was left out.
            max_rows: MOST_ROWS + 2,
            max_columns: MOST_COLUMNS + 1,
            max_cell_length: LONGEST_CELL,
            detect_csv: true,
        };
        let mut rows = parse_delimited_preview(text, delimiter, &limits).rows;
        let widest = rows.iter().map(Vec::len).max().unwrap_or(0);
        for row in &mut rows {
            row.truncate(MOST_COLUMNS);
        }
        let mut rows = rows.into_iter();
        let header = rows.next().unwrap_or_default();
        let mut rows: Vec<Vec<String>> = rows.collect();
        let cut_rows = rows.len() > MOST_ROWS;
        rows.truncate(MOST_ROWS);
        Self {
            header,
            rows,
            columns: widest.min(MOST_COLUMNS),
            cut_columns: widest > MOST_COLUMNS,
            cut_rows,
            bytes: text.len(),
        }
    }

    pub fn cell(&self, row: usize, column: usize) -> &str {
        self.rows
            .get(row)
            .and_then(|row| row.get(column))
            .map(String::as_str)
            .unwrap_or_default()
    }

    /// The places of the rows in the order of `sort`. Equal rows keep the order of the file.
    pub fn order(&self, sort: Option<Sort>) -> Vec<u32> {
        let mut order: Vec<u32> = (0..self.rows.len() as u32).collect();
        let Some(sort) = sort else {
            return order;
        };
        let keys: Vec<Key> = (0..self.rows.len())
            .map(|row| Key::of(self.cell(row, sort.column)))
            .collect();
        order.sort_by(|left, right| {
            keys[*left as usize].compare(&keys[*right as usize], sort.descending)
        });
        order
    }

    /// The longest text of each column, in characters, among the first rows.
    pub fn widths(&self) -> Vec<usize> {
        let mut widths = vec![0; self.columns];
        for row in std::iter::once(&self.header).chain(self.rows.iter().take(MEASURED)) {
            for (width, cell) in widths.iter_mut().zip(row) {
                *width = (*width).max(cell.chars().take(LONGEST_CELL).count());
            }
        }
        widths
    }
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use super::*;

    fn column(sheet: &Sheet, sort: Option<Sort>, column: usize) -> Vec<&str> {
        let order = sheet.order(sort).into_iter();
        order.map(|row| sheet.cell(row as usize, column)).collect()
    }

    #[test]
    fn a_column_sorts_up_then_down_then_back() {
        let sheet = Sheet::read("name,size\nb,10\nA,9\n,\nc,x\n", ',');
        let mut sort = Sort::next(None, 1);
        assert_eq!(column(&sheet, sort, 1), ["9", "10", "x", ""]);
        sort = Sort::next(sort, 1);
        assert_eq!(column(&sheet, sort, 1), ["x", "10", "9", ""]);
        assert_eq!(Sort::next(sort, 1), None);
        assert_eq!(column(&sheet, Sort::next(sort, 0), 0), ["A", "b", "c", ""]);
        assert_eq!(column(&sheet, None, 0), ["b", "A", "", "c"]);
    }

    #[test]
    fn keeps_quoted_cells_and_uneven_rows() {
        let sheet = Sheet::read("a,b,c\n\"x, y\",\"two\nlines\"\n1,2,3,4\n", ',');
        assert_eq!(sheet.columns, 4);
        assert_eq!(sheet.cell(0, 0), "x, y");
        assert_eq!(sheet.cell(0, 1), "two\nlines");
        assert_eq!(sheet.cell(0, 3), "");
        assert_eq!(sheet.widths(), [4, 9, 1, 1]);
    }

    #[test]
    fn says_when_columns_were_left_out() {
        let wide = vec!["1"; MOST_COLUMNS + 5].join(",");
        let sheet = Sheet::read(&format!("{wide}\n{wide}\n"), ',');
        assert_eq!(sheet.columns, MOST_COLUMNS);
        assert!(sheet.cut_columns && !sheet.cut_rows);
        assert_eq!(sheet.rows.len(), 1);
        assert!(!Sheet::read("a,b\n1,2", ',').cut_columns);
    }

    #[test]
    fn many_rows_are_all_there() {
        let text: String = (0..50_000).map(|row| format!("{row},x\n")).collect();
        let sheet = Sheet::read(&text, ',');
        assert_eq!(sheet.rows.len(), 49_999);
        assert!(!sheet.cut_rows);
    }
}
