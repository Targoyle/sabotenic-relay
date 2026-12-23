use std::fmt::{self, Display, Formatter};

const MILLIS_PER_DAY: u64 = 24 * 60 * 60 * 1000;
const DAYS_PER_ERA: u64 = 146_097;
const YEARS_PER_ERA: u64 = 400;
const DAYS_BEFORE_EPOCH: u64 = 719_468;
const FIRST_YEAR: u64 = 1970;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day {
    since_epoch: u64,
}

impl Day {
    pub fn of(unix_millis: u64) -> Self {
        Self {
            since_epoch: unix_millis / MILLIS_PER_DAY,
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split('-').map(|part| part.parse::<u32>().ok());
        let year = numbers.next()??;
        let month = numbers.next()??;
        let day = numbers.next()??;
        let parsed = Self::from_date(year.into(), month.into(), day.into())?;
        (parsed.to_string() == text).then_some(parsed)
    }

    fn from_date(year: u64, month: u64, day: u64) -> Option<Self> {
        if year < FIRST_YEAR || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
            return None;
        }
        let year_from_march = if month > 2 { year } else { year - 1 };
        let month_from_march = (month + 9) % 12;
        let day_of_year = (153 * month_from_march + 2) / 5 + day - 1;
        let year_of_era = year_from_march % YEARS_PER_ERA;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = year_from_march / YEARS_PER_ERA * DAYS_PER_ERA + day_of_era;
        Some(Self {
            since_epoch: days.checked_sub(DAYS_BEFORE_EPOCH)?,
        })
    }

    fn date(self) -> (u64, u64, u64) {
        let days = self.since_epoch + DAYS_BEFORE_EPOCH;
        let day_of_era = days % DAYS_PER_ERA;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_from_march = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
        let (month, years_added) = match month_from_march {
            0..=9 => (month_from_march + 3, 0),
            _ => (month_from_march - 9, 1),
        };
        let year = days / DAYS_PER_ERA * YEARS_PER_ERA + year_of_era + years_added;
        (year, month, day)
    }

    pub fn days_since(self, earlier: Self) -> u64 {
        self.since_epoch.saturating_sub(earlier.since_epoch)
    }
}

impl Display for Day {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let (year, month, day) = self.date();
        write!(f, "{year:04}-{month:02}-{day:02}")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UtcTime {
    unix_millis: u64,
}

impl UtcTime {
    pub fn new(unix_millis: u64) -> Self {
        Self { unix_millis }
    }

    pub fn day(self) -> Day {
        Day::of(self.unix_millis)
    }
}

impl Display for UtcTime {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        let in_day = self.unix_millis % MILLIS_PER_DAY;
        let (seconds, millis) = (in_day / 1000, in_day % 1000);
        let (minutes, second) = (seconds / 60, seconds % 60);
        let (hour, minute) = (minutes / 60, minutes % 60);
        write!(
            f,
            "{}T{hour:02}:{minute:02}:{second:02}.{millis:03}Z",
            self.day()
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DAY: u64 = 86_400;

    #[test]
    fn 時刻を_utc_の_rfc_3339_の形で書く() {
        for (seconds, millis, expected) in [
            (0, 0, "1970-01-01T00:00:00.000Z"),
            (0, 1, "1970-01-01T00:00:00.001Z"),
            (DAY - 1, 999, "1970-01-01T23:59:59.999Z"),
            (DAY, 0, "1970-01-02T00:00:00.000Z"),
            (951_782_399, 999, "2000-02-28T23:59:59.999Z"),
            (951_782_400, 0, "2000-02-29T00:00:00.000Z"),
            (951_868_800, 0, "2000-03-01T00:00:00.000Z"),
            (1_709_164_800, 0, "2024-02-29T00:00:00.000Z"),
            (1_735_689_599, 999, "2024-12-31T23:59:59.999Z"),
            (1_735_689_600, 0, "2025-01-01T00:00:00.000Z"),
            (1_740_787_200, 45, "2025-03-01T00:00:00.045Z"),
            (4_107_542_400, 0, "2100-03-01T00:00:00.000Z"),
        ] {
            let time = UtcTime::new(seconds * 1000 + millis);
            assert_eq!(time.to_string(), expected);
        }
    }

    #[test]
    fn 日付は_1970_年から_400_年の周期を越えるまで_暦のとおりに_1_日ずつ進む() {
        let is_leap = |year: u64| {
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400))
        };
        let mut since_epoch = 0;
        for year in 1970..2410 {
            let february = if is_leap(year) { 29 } else { 28 };
            let lengths = [31, february, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
            for (month, length) in (1..).zip(lengths) {
                for date in 1..=length {
                    let day = Day { since_epoch };
                    assert_eq!(day.date(), (year, month, date));
                    assert_eq!(Day::parse(&day.to_string()), Some(day));
                    since_epoch += 1;
                }
            }
        }
    }

    #[test]
    fn 暦に無い日付と_決まった書き方でない日付は読まない() {
        for text in [
            "",
            "2026-12",
            "2026-12-23-1",
            "2026-02-29",
            "2100-02-29",
            "2026-04-31",
            "2026-13-01",
            "2026-00-10",
            "2026-01-00",
            "1969-12-31",
            "2026-1-1",
            "+2026-01-01",
            "2026-+1-01",
            "02026-01-01",
            "4294967295-01-01x",
            "99999999999-01-01",
        ] {
            assert_eq!(Day::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn とても大きい時刻でも_止まらずに書く() {
        assert!(UtcTime::new(u64::MAX).to_string().ends_with("Z"));
        assert_eq!(
            Day::parse("4294967295-12-31").map(|day| day.date().0),
            Some(4_294_967_295)
        );
    }
}
