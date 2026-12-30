//! Strict five-field cron schedules in local civil time.

use chrono::{DateTime, Datelike, NaiveDate, TimeZone};

/// Maximum UTF-8 byte length accepted for a cron expression.
pub(crate) const MAX_SCHEDULE_BYTES: usize = 128;
const MAX_SEARCH_DAYS: usize = 146_097; // One Gregorian 400-year cycle.
/// First date of the satisfiability scan. It is a fixed Gregorian epoch, not
/// the current date, so calendar proof never reads the wall clock.
const SATISFIABILITY_EPOCH_YEAR: i32 = 2000;

/// Parsed schedule fields. Each mask uses the field's natural numeric value.
#[derive(Debug, Clone)]
pub(crate) struct LocalSchedule {
    minutes: u64,
    hours: u64,
    month_days: u64,
    months: u64,
    week_days: u64,
    month_day_wildcard: bool,
    week_day_wildcard: bool,
}

impl LocalSchedule {
    /// Parse ordinary five-field numeric cron syntax and supported aliases.
    pub(crate) fn parse(expression: &str) -> Result<Self, String> {
        if expression.is_empty() || expression.len() > MAX_SCHEDULE_BYTES {
            return Err(format!(
                "schedule must contain 1..={MAX_SCHEDULE_BYTES} UTF-8 bytes"
            ));
        }
        let normalized = match expression.trim() {
            "@hourly" => "0 * * * *",
            "@daily" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            value => value,
        };
        let fields: Vec<_> = normalized.split_whitespace().collect();
        if fields.len() != 5 {
            return Err("schedule must use exactly five cron fields".to_owned());
        }

        let (minutes, _) = parse_field(fields[0], 0, 59)?;
        let (hours, _) = parse_field(fields[1], 0, 23)?;
        let (month_days, month_day_wildcard) = parse_field(fields[2], 1, 31)?;
        let (months, _) = parse_field(fields[3], 1, 12)?;
        let (week_days, week_day_wildcard) = parse_field(fields[4], 0, 6)?;

        Ok(Self {
            minutes,
            hours,
            month_days,
            months,
            week_days,
            month_day_wildcard,
            week_day_wildcard,
        })
    }

    /// Prove that at least one Gregorian date in a 400-year cycle satisfies
    /// this schedule.
    ///
    /// The walk starts at a fixed calendar epoch, uses the same
    /// [`Self::date_matches`] semantics as runtime scheduling, and stops at the
    /// first match, so it is deterministic, independent of the current wall
    /// clock and of the host timezone, and allocation-free.
    pub(crate) fn is_satisfiable(&self) -> bool {
        let Some(mut date) = NaiveDate::from_ymd_opt(SATISFIABILITY_EPOCH_YEAR, 1, 1) else {
            return false;
        };
        for _ in 0..MAX_SEARCH_DAYS {
            if self.date_matches(date) {
                return true;
            }
            let Some(next) = date.succ_opt() else {
                break;
            };
            date = next;
        }
        false
    }

    /// Return the next matching instant strictly after `after`.
    ///
    /// Every matching civil time on a date is evaluated before selecting the
    /// earliest instant strictly after `after`. During a fall-back fold a civil
    /// minute maps to two instants; returning an earlier minute's second
    /// (post-transition) instance immediately would skip later minutes that
    /// still occur in the first (pre-transition) pass. Skipped
    /// `LocalResult::None` times stay skipped and both ambiguous instances
    /// remain eligible in instant order.
    pub(crate) fn next_after<Tz: TimeZone>(
        &self,
        after: &DateTime<Tz>,
    ) -> Result<DateTime<Tz>, String> {
        let mut date = after.date_naive();
        for _ in 0..MAX_SEARCH_DAYS {
            if self.date_matches(date) {
                let mut best: Option<DateTime<Tz>> = None;
                for hour in 0..24 {
                    if self.hours & (1 << hour) == 0 {
                        continue;
                    }
                    for minute in 0..60 {
                        if self.minutes & (1 << minute) == 0 {
                            continue;
                        }
                        let Some(civil) = date.and_hms_opt(hour, minute, 0) else {
                            continue;
                        };
                        match after.timezone().from_local_datetime(&civil) {
                            chrono::LocalResult::Single(candidate) => {
                                if candidate > *after
                                    && best.as_ref().is_none_or(|current| candidate < *current)
                                {
                                    best = Some(candidate);
                                }
                            }
                            chrono::LocalResult::Ambiguous(first, second) => {
                                for candidate in [first, second] {
                                    if candidate > *after
                                        && best.as_ref().is_none_or(|current| candidate < *current)
                                    {
                                        best = Some(candidate);
                                    }
                                }
                            }
                            chrono::LocalResult::None => {}
                        }
                    }
                }
                if let Some(candidate) = best {
                    return Ok(candidate);
                }
            }
            date = date
                .succ_opt()
                .ok_or_else(|| "cron expression has no future occurrence".to_owned())?;
        }
        Err("cron expression has no future occurrence within 400 years".to_owned())
    }

    fn date_matches(&self, date: NaiveDate) -> bool {
        let month = date.month() as usize;
        let month_day = date.day() as usize;
        let week_day = date.weekday().num_days_from_sunday() as usize;
        let month_matches = self.months & (1 << month) != 0;
        let month_day_matches = self.month_days & (1 << month_day) != 0;
        let week_day_matches = self.week_days & (1 << week_day) != 0;
        // Vixie cron day semantics: a wildcard day field constrains the
        // other mask to an intersection rather than replacing it. `*/n` is a
        // wildcard field with a selective mask, so it participates in the AND
        // just like a literal `*`; only non-wildcard DOM and DOW are ORed.
        let day_matches = if self.month_day_wildcard || self.week_day_wildcard {
            month_day_matches && week_day_matches
        } else {
            month_day_matches || week_day_matches
        };
        month_matches && day_matches
    }
}

fn parse_field(value: &str, minimum: usize, maximum: usize) -> Result<(u64, bool), String> {
    let mut mask = 0_u64;
    let mut wildcard = false;
    for item in value.split(',') {
        if item.is_empty() {
            return Err("empty cron list item".to_owned());
        }
        let mut step_parts = item.split('/');
        let base = step_parts.next().unwrap_or_default();
        let step = match step_parts.next() {
            Some(value) => {
                let step = value
                    .parse::<usize>()
                    .map_err(|_| "cron step must be a positive integer".to_owned())?;
                if step == 0 {
                    return Err("cron step must be a positive integer".to_owned());
                }
                step
            }
            None => 1,
        };
        if step_parts.next().is_some() {
            return Err("cron field has more than one step separator".to_owned());
        }

        let (start, end, is_wildcard) = if base == "*" {
            (minimum, maximum, true)
        } else if let Some((start, end)) = base.split_once('-') {
            let start = parse_number(start, minimum, maximum)?;
            let end = parse_number(end, minimum, maximum)?;
            if start > end {
                return Err("cron ranges must be ascending".to_owned());
            }
            (start, end, false)
        } else {
            let start = parse_number(base, minimum, maximum)?;
            (
                start,
                if item.contains('/') { maximum } else { start },
                false,
            )
        };
        wildcard |= is_wildcard;
        for selected in (start..=end).step_by(step) {
            mask |= 1_u64 << selected;
        }
    }
    if mask == 0 {
        return Err("cron field selects no values".to_owned());
    }
    Ok((mask, wildcard))
}

fn parse_number(value: &str, minimum: usize, maximum: usize) -> Result<usize, String> {
    let number = value
        .parse::<usize>()
        .map_err(|_| "cron fields accept numeric values only".to_owned())?;
    if !(minimum..=maximum).contains(&number) {
        return Err(format!(
            "cron value {number} is outside {minimum}..={maximum}"
        ));
    }
    Ok(number)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Local, NaiveDate, TimeZone, Timelike, Utc};
    use chrono_tz::America::New_York;

    fn local(year: i32, month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Local> {
        Utc.with_ymd_and_hms(year, month, day, hour, minute, 0)
            .unwrap()
            .with_timezone(&Local)
    }

    #[test]
    fn five_field_contract_and_aliases() {
        for expression in [
            "* * * * *",
            "0 3 * * 0",
            "0 0 1 * *",
            "0,30 8-18/2 * * 1-5",
            "@hourly",
            "@daily",
            "@weekly",
            "@monthly",
        ] {
            assert!(LocalSchedule::parse(expression).is_ok(), "{expression}");
        }
        for expression in [
            "0 0 1 *",
            "0 0 1 * * 2026",
            "0 0 1 * * *",
            "@reboot",
            "0 3 * * SUN",
            "*/0 * * * *",
            "60 * * * *",
            "5-1 * * * *",
        ] {
            assert!(LocalSchedule::parse(expression).is_err(), "{expression}");
        }
    }

    #[test]
    fn minute_weekday_month_leap_dom_dow_and_exclusive_semantics() {
        let after = local(2026, 10, 3, 12, 0);
        let every_minute = LocalSchedule::parse("* * * * *").unwrap();
        assert_eq!(every_minute.next_after(&after).unwrap().minute(), 1);

        let weekly = LocalSchedule::parse("0 0 * * 0").unwrap();
        assert_eq!(
            weekly.next_after(&after).unwrap().weekday(),
            chrono::Weekday::Sun
        );

        let month = LocalSchedule::parse("0 0 1 * *").unwrap();
        assert_eq!(month.next_after(&after).unwrap().day(), 1);

        let leap = LocalSchedule::parse("0 0 29 2 *").unwrap();
        assert_eq!(
            leap.next_after(&local(2025, 3, 1, 0, 0)).unwrap().year(),
            2028
        );

        let dom_dow = LocalSchedule::parse("0 0 1 * 1").unwrap();
        let after = local(2026, 6, 30, 23, 59);
        assert_eq!(
            dom_dow.next_after(&after).unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 7, 1).unwrap()
        );
        let stepped_wildcard = LocalSchedule::parse("0 0 */1 * 1").unwrap();
        assert_eq!(
            stepped_wildcard.next_after(&after).unwrap().date_naive(),
            NaiveDate::from_ymd_opt(2026, 7, 6).unwrap()
        );
        // A stepped wildcard day field keeps its selective mask instead of
        // being replaced by an unconstrained wildcard.
        let stepped_days = LocalSchedule::parse("0 0 */2 * *").unwrap();
        assert_eq!(
            stepped_days
                .next_after(&local(2026, 7, 1, 23, 59))
                .unwrap()
                .date_naive(),
            NaiveDate::from_ymd_opt(2026, 7, 3).unwrap()
        );
        // Stepped DOM *and* a weekday both constrain the date: only odd-date
        // Mondays match, so July 6 (even Monday) is skipped for July 13.
        let stepped_and_weekday = LocalSchedule::parse("0 0 */2 * 1").unwrap();
        assert_eq!(
            stepped_and_weekday
                .next_after(&local(2026, 7, 1, 23, 59))
                .unwrap()
                .date_naive(),
            NaiveDate::from_ymd_opt(2026, 7, 13).unwrap()
        );
        // A literal wildcard DOM still intersects with an explicit weekday.
        let wildcard_and_weekday = LocalSchedule::parse("0 0 * * 1").unwrap();
        assert_eq!(
            wildcard_and_weekday
                .next_after(&local(2026, 7, 1, 23, 59))
                .unwrap()
                .date_naive(),
            NaiveDate::from_ymd_opt(2026, 7, 6).unwrap()
        );

        let instant = local(2026, 10, 3, 12, 0);
        assert!(every_minute.next_after(&instant).unwrap() > instant);
    }

    #[test]
    fn satisfiability_rejects_only_calendar_impossible_expressions() {
        for expression in [
            "* * * * *",
            "0 0 29 2 *",
            "0 0 31 1,3,5,7,8,10,12 *",
            // Traditional DOM/DOW OR behavior: the impossible day-of-month is
            // still satisfied by a Monday in February.
            "0 0 31 2 1",
            "0 0 * 2 1",
            "0 0 31 2 1-5",
            "0 0 30 2,4 *",
        ] {
            assert!(
                LocalSchedule::parse(expression).unwrap().is_satisfiable(),
                "{expression}"
            );
        }
        for expression in ["0 0 31 2 *", "0 0 30 2 *", "0 0 31 2,4 *", "0 0 31 2 */1"] {
            let schedule = LocalSchedule::parse(expression).unwrap();
            assert!(!schedule.is_satisfiable(), "{expression}");
            // A satisfiable expression is the exact complement of an
            // uncomputable next occurrence.
            assert_eq!(
                schedule.is_satisfiable(),
                schedule.next_after(&local(2026, 1, 1, 0, 0)).is_ok(),
                "{expression}"
            );
        }
    }

    #[test]
    fn leap_day_schedule_finds_a_real_leap_year_occurrence() {
        let leap = LocalSchedule::parse("0 0 29 2 *").unwrap();
        let next = leap
            .next_after(&local(2025, 3, 1, 0, 0))
            .unwrap()
            .date_naive();
        assert_eq!(next, NaiveDate::from_ymd_opt(2028, 2, 29).unwrap());
    }

    #[test]
    fn civil_time_skips_spring_gap_and_returns_both_fall_overlap_instants() {
        let spring = New_York.with_ymd_and_hms(2026, 3, 8, 1, 59, 0).unwrap();
        let two_thirty = LocalSchedule::parse("30 2 * * *").unwrap();
        let next = two_thirty.next_after(&spring).unwrap();
        assert_eq!(next.date_naive().to_string(), "2026-03-09");

        let fall = New_York.with_ymd_and_hms(2026, 11, 1, 0, 59, 0).unwrap();
        let one_thirty = LocalSchedule::parse("30 1 * * *").unwrap();
        let first = one_thirty.next_after(&fall).unwrap();
        let second = one_thirty.next_after(&first).unwrap();
        assert_eq!(first.hour(), 1);
        assert_eq!(second.hour(), 1);
        assert_eq!(first.date_naive(), second.date_naive());
        assert_ne!(first.offset(), second.offset());
        assert!(second > first);
    }

    #[test]
    fn fall_back_runs_later_minutes_before_the_repeated_hour() {
        // 2026-11-01 01:05 EDT (first pass of the repeated 01:xx hour).
        let after = Utc
            .with_ymd_and_hms(2026, 11, 1, 5, 5, 0)
            .unwrap()
            .with_timezone(&New_York);
        let every_minute = LocalSchedule::parse("* * * * *").unwrap();
        let next = every_minute.next_after(&after).unwrap();
        assert_eq!(
            next.timestamp_millis(),
            Utc.with_ymd_and_hms(2026, 11, 1, 5, 6, 0)
                .unwrap()
                .timestamp_millis()
        );
        assert_eq!(next.hour(), 1);
        assert_eq!(next.minute(), 6);
        assert_eq!(next.offset(), after.offset());

        // The minute after the first pass's 01:59 is the second pass's 01:00.
        let after_first_pass = Utc
            .with_ymd_and_hms(2026, 11, 1, 5, 59, 0)
            .unwrap()
            .with_timezone(&New_York);
        let next = every_minute.next_after(&after_first_pass).unwrap();
        assert_eq!(
            next.timestamp_millis(),
            Utc.with_ymd_and_hms(2026, 11, 1, 6, 0, 0)
                .unwrap()
                .timestamp_millis()
        );
    }

    #[test]
    fn fall_back_runs_both_repeated_instances_in_order_without_skipping_minutes() {
        let before = Utc
            .with_ymd_and_hms(2026, 11, 1, 4, 59, 0)
            .unwrap()
            .with_timezone(&New_York);
        let schedule = LocalSchedule::parse("0,30 1 * * *").unwrap();
        let expected = [
            Utc.with_ymd_and_hms(2026, 11, 1, 5, 0, 0)
                .unwrap()
                .timestamp_millis(),
            Utc.with_ymd_and_hms(2026, 11, 1, 5, 30, 0)
                .unwrap()
                .timestamp_millis(),
            Utc.with_ymd_and_hms(2026, 11, 1, 6, 0, 0)
                .unwrap()
                .timestamp_millis(),
            Utc.with_ymd_and_hms(2026, 11, 1, 6, 30, 0)
                .unwrap()
                .timestamp_millis(),
        ];
        let mut after = before;
        for expected_ms in expected {
            let next = schedule.next_after(&after).unwrap();
            assert_eq!(next.timestamp_millis(), expected_ms);
            after = next;
        }
    }
}
