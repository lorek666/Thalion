//! Pure five-field cron evaluation over caller-supplied local wall-clock values.

use time::{Date, Duration, Month, PrimitiveDateTime, Time};

/// Fixed, sanitized errors returned while parsing a cron expression.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CronError {
    /// The expression is too long to parse safely.
    #[error("cron expression is too long")]
    ExpressionTooLong,
    /// The expression is malformed or cannot match any date.
    #[error("invalid cron expression")]
    InvalidExpression,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Field {
    values: u64,
    min: u8,
    max: u8,
    wildcard: bool,
}

impl Field {
    fn contains(self, value: u8) -> bool {
        value >= self.min && value <= self.max && self.values & (1_u64 << value) != 0
    }

    fn iter(self) -> impl Iterator<Item = u8> {
        (self.min..=self.max).filter(move |value| self.contains(*value))
    }
}

/// A parsed five-field cron schedule.
///
/// `matches` and `next_after` use the supplied `PrimitiveDateTime` as local wall-clock time.
/// The caller is responsible for converting between UTC and the user's local time zone.
/// When both day-of-month and day-of-week are restricted, their match is the Vixie cron union;
/// otherwise both fields must match.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSchedule {
    expression: String,
    minute: Field,
    hour: Field,
    day_of_month: Field,
    month: Field,
    day_of_week: Field,
}

/// The number of scheduled occurrences found before a bounded scan stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MissedRuns {
    /// Number of occurrences counted, capped at the caller's requested limit.
    pub count: u32,
    /// Whether at least one additional occurrence existed beyond `count`.
    pub capped: bool,
}

impl CronSchedule {
    /// Parse a five-field cron expression and normalize field spacing.
    pub fn parse(expression: &str) -> Result<Self, CronError> {
        if expression.len() > 128 {
            return Err(CronError::ExpressionTooLong);
        }
        if expression.is_empty()
            || !expression.is_ascii()
            || expression.chars().any(char::is_control)
        {
            return Err(CronError::InvalidExpression);
        }

        let fields: Vec<_> = expression
            .split(' ')
            .filter(|field| !field.is_empty())
            .collect();
        let [minute, hour, day_of_month, month, day_of_week] = fields.as_slice() else {
            return Err(CronError::InvalidExpression);
        };
        let minute = parse_field(minute, 0, 59, false)?;
        let hour = parse_field(hour, 0, 23, false)?;
        let day_of_month = parse_field(day_of_month, 1, 31, false)?;
        let month = parse_field(month, 1, 12, false)?;
        let day_of_week = parse_field(day_of_week, 0, 7, true)?;

        if day_of_week.wildcard && !day_exists_in_selected_months(day_of_month, month) {
            return Err(CronError::InvalidExpression);
        }

        Ok(Self {
            expression: fields.join(" "),
            minute,
            hour,
            day_of_month,
            month,
            day_of_week,
        })
    }

    /// Return the canonical expression with one space between fields.
    pub fn as_str(&self) -> &str {
        &self.expression
    }

    /// Check whether the supplied local wall-clock time matches this schedule.
    /// Seconds and subsecond components do not affect the match.
    pub fn matches(&self, datetime: PrimitiveDateTime) -> bool {
        if !self.minute.contains(datetime.minute())
            || !self.hour.contains(datetime.hour())
            || !self.month.contains(datetime.month().into())
        {
            return false;
        }
        self.matches_day(datetime.date())
    }

    /// Find the next matching local wall-clock minute strictly after `after`.
    ///
    /// Search advances by selected months, matching dates, allowed hours, and allowed minutes;
    /// it never scans every minute in the interval. The bounded search covers ten calendar years.
    pub fn next_after(&self, after: PrimitiveDateTime) -> Option<PrimitiveDateTime> {
        let floor_time = Time::from_hms(after.hour(), after.minute(), 0).ok()?;
        let first =
            PrimitiveDateTime::new(after.date(), floor_time).checked_add(Duration::minutes(1))?;
        let first_date = first.date();
        let first_minute = u16::from(first.hour()) * 60 + u16::from(first.minute());
        let mut year = first_date.year();
        let mut month = first_date.month();

        for month_offset in 0..=120 {
            if self.month.contains(month.into()) {
                let first_day = if month_offset == 0 {
                    first_date.day()
                } else {
                    1
                };
                for day in first_day..=month.length(year) {
                    let date = Date::from_calendar_date(year, month, day).ok()?;
                    if !self.matches_day(date) {
                        continue;
                    }
                    let minimum = if date == first_date { first_minute } else { 0 };
                    if let Some(time) = self.next_matching_time(minimum) {
                        return Some(PrimitiveDateTime::new(date, time));
                    }
                }
            }

            if month_offset < 120 {
                if month == Month::December {
                    year = year.checked_add(1)?;
                }
                month = month.next();
            }
        }
        None
    }

    /// Count occurrences in `(after_exclusive, until_inclusive]`, stopping at `cap`.
    pub fn count_missed(
        &self,
        after_exclusive: PrimitiveDateTime,
        until_inclusive: PrimitiveDateTime,
        cap: u32,
    ) -> MissedRuns {
        if until_inclusive <= after_exclusive {
            return MissedRuns {
                count: 0,
                capped: false,
            };
        }

        let mut cursor = after_exclusive;
        let mut count = 0;
        while let Some(next) = self.next_after(cursor) {
            if next > until_inclusive {
                break;
            }
            if count == cap {
                return MissedRuns {
                    count,
                    capped: true,
                };
            }
            count += 1;
            cursor = next;
        }
        MissedRuns {
            count,
            capped: false,
        }
    }

    fn matches_day(&self, date: Date) -> bool {
        let dom_matches = self.day_of_month.contains(date.day());
        let dow_matches = self
            .day_of_week
            .contains(date.weekday().number_days_from_sunday());
        if self.day_of_month.wildcard || self.day_of_week.wildcard {
            dom_matches && dow_matches
        } else {
            dom_matches || dow_matches
        }
    }

    fn next_matching_time(&self, minimum: u16) -> Option<Time> {
        for hour in self.hour.iter() {
            for minute in self.minute.iter() {
                let value = u16::from(hour) * 60 + u16::from(minute);
                if value >= minimum {
                    return Time::from_hms(hour, minute, 0).ok();
                }
            }
        }
        None
    }
}

fn day_exists_in_selected_months(day_of_month: Field, month: Field) -> bool {
    (1..=12).any(|number| {
        if !month.contains(number) {
            return false;
        }
        let Ok(month) = Month::try_from(number) else {
            return false;
        };
        (1..=month.length(2000)).any(|day| day_of_month.contains(day))
    })
}

fn parse_field(expression: &str, min: u8, max: u8, day_of_week: bool) -> Result<Field, CronError> {
    let wildcard = expression == "*" || (expression.starts_with("*/") && !expression.contains(','));
    let mut values = 0_u64;
    for term in expression.split(',') {
        if term.is_empty() {
            return Err(CronError::InvalidExpression);
        }
        let (range, step) = match term.split_once('/') {
            Some((range, step)) if !step.is_empty() && !step.contains('/') => {
                if !step.bytes().all(|byte| byte.is_ascii_digit()) {
                    return Err(CronError::InvalidExpression);
                }
                let step = step.bytes().fold(0_u16, |value, byte| {
                    value
                        .saturating_mul(10)
                        .saturating_add(u16::from(byte - b'0'))
                });
                if step == 0 {
                    return Err(CronError::InvalidExpression);
                }
                (range, step)
            }
            Some(_) => return Err(CronError::InvalidExpression),
            None => (term, 1),
        };

        let (start, end) = if range == "*" {
            (min, max)
        } else if let Some((start, end)) = range.split_once('-') {
            let start = parse_number(start, min, max)?;
            let end = parse_number(end, min, max)?;
            if start > end {
                return Err(CronError::InvalidExpression);
            }
            (start, end)
        } else {
            if term.contains('/') {
                return Err(CronError::InvalidExpression);
            }
            let value = parse_number(range, min, max)?;
            (value, value)
        };

        let mut value = start;
        loop {
            let normalized = if day_of_week && value == 7 { 0 } else { value };
            values |= 1_u64 << normalized;
            let Some(next) = u16::from(value).checked_add(step) else {
                break;
            };
            if next > u16::from(end) {
                break;
            }
            value = u8::try_from(next).map_err(|_| CronError::InvalidExpression)?;
        }
    }

    if values == 0 {
        return Err(CronError::InvalidExpression);
    }
    Ok(Field {
        values,
        min: if day_of_week { 0 } else { min },
        max: if day_of_week { 6 } else { max },
        wildcard,
    })
}

fn parse_number(value: &str, min: u8, max: u8) -> Result<u8, CronError> {
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(CronError::InvalidExpression);
    }
    let value = value
        .parse::<u16>()
        .map_err(|_| CronError::InvalidExpression)?;
    if value < u16::from(min) || value > u16::from(max) {
        return Err(CronError::InvalidExpression);
    }
    u8::try_from(value).map_err(|_| CronError::InvalidExpression)
}

#[cfg(test)]
mod tests;
