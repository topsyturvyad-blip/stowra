use chrono::NaiveDate;
use serde::{Deserialize, Serialize};

use crate::{Error, NewDeliveryLine};

/// How to read a delivery from a file or a paste: under which headings each
/// thing may be found. `#2` means the second column whatever its heading.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DeliveryColumns {
    /// Is the first row headings? Without them only `#` columns are found.
    pub header: bool,
    pub material: Vec<String>,
    pub name: Vec<String>,
    pub quantity: Vec<String>,
    pub unit: Vec<String>,
    pub batch: Vec<String>,
    pub expiry: Vec<String>,
    pub hu: Vec<String>,
    pub serial: Vec<String>,
    /// Tried in this order, e.g. `%d.%m.%Y`.
    pub date_formats: Vec<String>,
}

impl Default for DeliveryColumns {
    fn default() -> Self {
        let list = |names: &[&str]| names.iter().map(|name| name.to_string()).collect();
        Self {
            header: true,
            material: list(&["material", "article", "sku", "code", "материал", "артикул"]),
            name: list(&["name", "description", "име", "описание"]),
            quantity: list(&["quantity", "qty", "pcs", "количество", "брой"]),
            unit: list(&["unit", "uom", "мярка"]),
            batch: list(&["batch", "lot", "партида"]),
            expiry: list(&["expiry", "expiry date", "best before", "срок", "годност"]),
            hu: list(&["pallet", "hu", "sscc", "палет"]),
            serial: list(&[
                "serial",
                "serial number",
                "s/n",
                "imei",
                "сериен",
                "сериен номер",
            ]),
            date_formats: list(&["%Y-%m-%d", "%d.%m.%Y", "%d/%m/%Y"]),
        }
    }
}

impl DeliveryColumns {
    /// Reads comma, semicolon or tab separated text, as saved by or copied
    /// from a spreadsheet.
    pub fn read(&self, text: &str) -> Result<Vec<NewDeliveryLine>, Error> {
        let text = text.trim_start_matches('\u{feff}');
        let first = text.lines().next().unwrap_or_default();
        let count = |separator: char| first.matches(separator).count();
        // The one the first row has most of.
        let separator = [',', ';', '\t'].into_iter().max_by_key(|s| count(*s));
        let rows: Vec<Vec<String>> = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .delimiter(separator.unwrap_or(',') as u8)
            .trim(csv::Trim::All)
            .from_reader(text.as_bytes())
            .deserialize()
            .collect::<Result<_, _>>()
            .map_err(|_| bad(1, "this is not a table"))?;
        let none = vec![];
        let header = if self.header {
            rows.first().unwrap_or(&none)
        } else {
            &none
        };
        let find = |names: &[String]| {
            names.iter().find_map(|name| match name.strip_prefix('#') {
                Some(number) => number.parse::<usize>().ok()?.checked_sub(1),
                None => header
                    .iter()
                    .position(|cell| cell.to_lowercase() == name.trim().to_lowercase()),
            })
        };
        let material = find(&self.material).ok_or(Error::NoColumn { column: "material" })?;
        let [name, quantity, unit, batch, expiry, hu, serial] = [
            &self.name,
            &self.quantity,
            &self.unit,
            &self.batch,
            &self.expiry,
            &self.hu,
            &self.serial,
        ]
        .map(|names| find(names));
        if quantity.is_none() && serial.is_none() {
            return Err(Error::NoColumn { column: "quantity" });
        }

        let mut lines = vec![];
        for (row, cells) in (1..).zip(&rows).skip(self.header.into()) {
            if cells.iter().all(String::is_empty) {
                continue;
            }
            let cell = |column: Option<usize>| {
                let text = column.and_then(|i| cells.get(i));
                text.filter(|text| !text.is_empty()).cloned()
            };
            let date = |text: String| {
                self.date_formats
                    .iter()
                    .find_map(|format| NaiveDate::parse_from_str(&text, format).ok())
                    .ok_or_else(|| bad(row, &format!("{text} is not a date")))
            };
            let serials = cell(serial).unwrap_or_default();
            lines.push(NewDeliveryLine {
                material: cell(Some(material))
                    .ok_or_else(|| bad(row, "the material is missing"))?,
                name: cell(name),
                batch: cell(batch),
                expiry: cell(expiry).map(date).transpose()?,
                hu: cell(hu),
                quantity: cell(quantity)
                    .map(|text| {
                        whole_number(&text)
                            .ok_or_else(|| bad(row, &format!("{text} is not a whole number")))
                    })
                    .transpose()?,
                unit: cell(unit),
                serials: serials
                    .split([',', ';', '|', ' ', '\n'])
                    .filter(|serial| !serial.is_empty())
                    .map(str::to_owned)
                    .collect(),
            });
        }
        Ok(lines)
    }
}

fn bad(row: i32, problem: &str) -> Error {
    Error::BadRow {
        row,
        problem: problem.to_owned(),
    }
}

/// "1 200" and "12.00" are fine; "1,200" could mean two things, so it is not.
fn whole_number(text: &str) -> Option<i64> {
    let text: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    match text.split_once(['.', ',']) {
        Some((whole, "0" | "00")) => whole.parse().ok(),
        Some(_) => None,
        None => text.parse().ok(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_spreadsheet_and_a_csv_file() {
        let columns = DeliveryColumns::default();
        let pasted =
            "Артикул\tБрой\tПалет\tСрок\n tv-1 \t1 200\tP1\t31.12.2030\n\t\t\t\ntv-2\t3,00\t\t";
        let lines = columns.read(pasted).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            (&*lines[0].material, lines[0].quantity),
            ("tv-1", Some(1200))
        );
        assert_eq!(lines[0].expiry, NaiveDate::from_ymd_opt(2030, 12, 31));
        assert_eq!((lines[1].quantity, &lines[1].hu), (Some(3), &None));

        let file = "\u{feff}SKU;Description;Serial\r\nTV-1;\"Big; black\";S1 S2\r\n";
        let lines = columns.read(file).unwrap();
        assert_eq!(lines[0].name.as_deref(), Some("Big; black"));
        assert_eq!(lines[0].serials, ["S1", "S2"]);
    }

    #[test]
    fn columns_by_own_name_or_by_number() {
        let columns: DeliveryColumns =
            serde_json::from_str(r##"{"header": false, "material": ["#2"], "quantity": ["#1"]}"##)
                .unwrap();
        let lines = columns.read("5,TV-1\n6,TV-2").unwrap();
        assert_eq!((&*lines[1].material, lines[1].quantity), ("TV-2", Some(6)));

        let columns: DeliveryColumns =
            serde_json::from_str(r#"{"material": ["Teilenummer"]}"#).unwrap();
        assert!(columns.read("teilenummer,qty\nX,1").is_ok());
        assert_eq!(
            columns.read("sku,qty\nX,1"),
            Err(Error::NoColumn { column: "material" })
        );
    }

    #[test]
    fn unreadable_cells_name_their_row() {
        let columns = DeliveryColumns::default();
        for (text, row) in [
            ("sku,qty\nA,1\nB,x", 3),
            ("sku,qty\n,1", 2),
            ("sku;qty\nA;1,200", 2),
            ("sku,qty,expiry\nA,1,31-31-2030", 2),
        ] {
            assert!(
                matches!(columns.read(text), Err(Error::BadRow { row: r, .. }) if r == row),
                "{text}"
            );
        }
        assert!(columns.read("").is_err());
    }
}
