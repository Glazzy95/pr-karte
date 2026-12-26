//! Zeitpunkte als Sekunden seit 1970 und als ISO-Text, wie GitHub ihn schreibt (immer UTC).

use std::time::{SystemTime, UNIX_EPOCH};

use crate::quelle::R;

pub fn jetzt() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// `2026-12-24T10:00:00Z`; Umrechnung nach Howard Hinnant, „days from civil“.
pub fn iso(sekunden: i64) -> String {
    let (tage, rest) = (sekunden.div_euclid(86_400), sekunden.rem_euclid(86_400));
    let z = tage + 719_468;
    let aera = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let tag = doy - (153 * mp + 2) / 5 + 1;
    let monat = if mp < 10 { mp + 3 } else { mp - 9 };
    let jahr = yoe + aera * 400 + i64::from(monat <= 2);
    let (h, m, s) = (rest / 3600, rest / 60 % 60, rest % 60);
    format!("{jahr:04}-{monat:02}-{tag:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn sekunden(text: &str) -> R<i64> {
    let teil = |von: usize, bis: usize| text.get(von..bis).and_then(|t| t.parse::<i64>().ok());
    let felder = (
        teil(0, 4),
        teil(5, 7),
        teil(8, 10),
        teil(11, 13),
        teil(14, 16),
        teil(17, 19),
    );
    let (Some(jahr), Some(monat), Some(tag), Some(h), Some(m), Some(s)) = felder else {
        return Err(format!("keine Zeit: {text}").into());
    };
    let y = jahr - i64::from(monat <= 2);
    let aera = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (monat + if monat > 2 { -3 } else { 9 }) + 2) / 5 + tag - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Ok((aera * 146_097 + doe - 719_468) * 86_400 + h * 3600 + m * 60 + s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hin_und_zurueck() {
        assert_eq!(iso(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso(1_709_164_800), "2024-02-29T00:00:00Z");
        for t in [
            "2024-02-29T23:59:59Z",
            "2026-12-31T00:00:01Z",
            "2027-03-01T12:30:00Z",
        ] {
            assert_eq!(iso(sekunden(t).unwrap()), t);
        }
        assert!(sekunden("gestern").is_err());
    }
}
