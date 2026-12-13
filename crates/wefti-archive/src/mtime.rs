//! The date strings that CMake accepts for an archive modification time
//! (`cmake -E tar --mtime=<date>` and `file(ARCHIVE_CREATE MTIME <date>)`).
//!
//! CMake 4.5.1 reads these strings with a free-form date grammar. A string is a sequence of
//! items in any order: one calendar date, a time of day, one time zone, and one day of the
//! week. Each numeric field can have any count of digits, so `1970-01-01 0:0:0 UTC` and
//! `1970-01-01 00:00:00 UTC` give the same time.

use jiff::{
    Timestamp,
    civil::{Date, DateTime, Time},
    tz::TimeZone,
};
use wefti_host::Host;

/// The longest digit run that a numeric field can have. Longer runs could overflow `u64`.
const MAX_DIGITS: usize = 18;

/// The time zone names, each with its offset east of UTC in hours.
const ZONES: &[(&str, i64)] = &[
    ("utc", 0),
    ("ut", 0),
    ("gmt", 0),
    ("z", 0),
    ("wet", 0),
    ("bst", 1),
    ("wat", -1),
    ("at", -2),
    ("ast", -4),
    ("adt", -3),
    ("est", -5),
    ("edt", -4),
    ("cst", -6),
    ("cdt", -5),
    ("mst", -7),
    ("mdt", -6),
    ("pst", -8),
    ("pdt", -7),
    ("yst", -9),
    ("ydt", -8),
    ("hst", -10),
    ("hdt", -9),
    ("cat", -10),
    ("ahst", -10),
    ("nt", -11),
    ("idlw", -12),
    ("cet", 1),
    ("met", 1),
    ("mewt", 1),
    ("mest", 2),
    ("swt", 1),
    ("sst", 2),
    ("fwt", 1),
    ("fst", 2),
    ("eet", 2),
    ("bt", 3),
    ("zp4", 4),
    ("zp5", 5),
    ("zp6", 6),
    ("wast", 7),
    ("wadt", 8),
    ("cct", 8),
    ("jst", 9),
    ("east", 10),
    ("eadt", 11),
    ("gst", 10),
    ("nzt", 12),
    ("nzst", 12),
    ("nzdt", 13),
    ("idle", 12),
];

const MONTHS: [&str; 12] = [
    "january",
    "february",
    "march",
    "april",
    "may",
    "june",
    "july",
    "august",
    "september",
    "october",
    "november",
    "december",
];

const WEEKDAYS: [&str; 7] = [
    "sunday",
    "monday",
    "tuesday",
    "wednesday",
    "thursday",
    "friday",
    "saturday",
];

/// Parse a CMake archive modification time into seconds since the Unix epoch.
///
/// `@<seconds>` gives the seconds directly. Other values use the free-form date grammar,
/// for example `1970-01-01 0:0:0 UTC`, `2020/3/4 5:06 pm`, `4 Mar 2020 05:06:07 +0100`, and
/// `Wed, 4 Mar 2020 5:6:7 GMT`. A value without a time zone uses the host time zone. A value
/// without a date uses the current date. The result is `None` for a value that CMake rejects:
/// unknown words, invalid fields, and times before the epoch.
pub fn parse_archive_mtime(host: &dyn Host, value: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(value).ok()?;
    if let Some(epoch) = text.strip_prefix('@') {
        return u64::try_from(epoch.parse::<i64>().ok()?).ok();
    }
    let mut fields = Fields::default();
    fields.read(&tokenize(text)?)?;
    fields.resolve(host)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Sign {
    Unsigned,
    Plus,
    Minus,
}

#[derive(Clone, Copy)]
struct Number {
    magnitude: u64,
    digits: usize,
    sign: Sign,
}

impl Number {
    fn unsigned(self) -> bool {
        self.sign == Sign::Unsigned
    }

    fn negative(self) -> bool {
        self.sign == Sign::Minus
    }
}

#[derive(Clone, Copy)]
enum Meridian {
    Am,
    Pm,
}

#[derive(Clone, Copy)]
enum Token {
    Number(Number),
    /// A month name, as a number from 1 to 12.
    Month(u64),
    Weekday,
    /// A time zone name, with its offset east of UTC in seconds.
    Zone(i64),
    Meridian(Meridian),
    /// `now` or `today`: these words do not change the result.
    Now,
    Colon,
    Slash,
    Comma,
    Dash,
}

fn tokenize(text: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut rest = text.as_bytes();
    while let Some((&byte, tail)) = rest.split_first() {
        let token = match byte {
            b'(' => {
                rest = skip_comment(tail);
                continue;
            }
            b'0'..=b'9' => {
                let (number, tail) = number(rest, Sign::Unsigned)?;
                rest = tail;
                Token::Number(number)
            }
            b'+' | b'-' if tail.first().is_some_and(u8::is_ascii_digit) => {
                let sign = if byte == b'+' {
                    Sign::Plus
                } else {
                    Sign::Minus
                };
                let (number, tail) = number(tail, sign)?;
                rest = tail;
                Token::Number(number)
            }
            byte if byte.is_ascii_alphabetic() => {
                let end = rest
                    .iter()
                    .position(|byte| !byte.is_ascii_alphanumeric() && *byte != b'.')
                    .unwrap_or(rest.len());
                let (word, tail) = rest.split_at(end);
                rest = tail;
                word_token(word)?
            }
            byte => {
                rest = tail;
                match byte {
                    b':' => Token::Colon,
                    b'/' => Token::Slash,
                    b',' => Token::Comma,
                    b'-' => Token::Dash,
                    byte if byte.is_ascii_whitespace() => continue,
                    _ => return None,
                }
            }
        };
        tokens.push(token);
    }
    Some(tokens)
}

/// Skip a parenthesized comment. Comments can nest, and an open comment ends at the end of
/// the text.
fn skip_comment(mut rest: &[u8]) -> &[u8] {
    let mut depth = 1_usize;
    while let Some((&byte, tail)) = rest.split_first() {
        rest = tail;
        match byte {
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    break;
                }
            }
            _ => {}
        }
    }
    rest
}

fn number(text: &[u8], sign: Sign) -> Option<(Number, &[u8])> {
    let digits = text
        .iter()
        .position(|byte| !byte.is_ascii_digit())
        .unwrap_or(text.len());
    if digits > MAX_DIGITS {
        return None;
    }
    let (run, rest) = text.split_at(digits);
    let magnitude = run
        .iter()
        .fold(0_u64, |value, digit| value * 10 + u64::from(digit - b'0'));
    let number = Number {
        magnitude,
        digits,
        sign,
    };
    Some((number, rest))
}

fn word_token(word: &[u8]) -> Option<Token> {
    let word = word
        .iter()
        .filter(|byte| **byte != b'.')
        .map(u8::to_ascii_lowercase)
        .collect::<Vec<_>>();
    let word = std::str::from_utf8(&word).ok()?;
    let abbreviates = |name: &&str| word.len() >= 3 && name.starts_with(word);
    if let Some(index) = MONTHS.iter().position(abbreviates) {
        return Some(Token::Month(index as u64 + 1));
    }
    if WEEKDAYS.iter().any(abbreviates) {
        return Some(Token::Weekday);
    }
    if let Some((_, hours)) = ZONES.iter().find(|(name, _)| *name == word) {
        return Some(Token::Zone(hours * 3_600));
    }
    match word {
        "am" => Some(Token::Meridian(Meridian::Am)),
        "pm" => Some(Token::Meridian(Meridian::Pm)),
        "now" | "today" => Some(Token::Now),
        _ => military_zone(word),
    }
}

/// The one-letter military time zones. `j` is not a zone. These follow the RFC 822 signs,
/// so `a` to `m` are west of UTC and `n` to `y` are east of UTC.
fn military_zone(word: &str) -> Option<Token> {
    let &[letter] = word.as_bytes() else {
        return None;
    };
    let hours = match letter {
        b'a'..=b'i' => -i64::from(letter - b'a' + 1),
        b'k'..=b'm' => -i64::from(letter - b'k' + 10),
        b'n'..=b'y' => i64::from(letter - b'n' + 1),
        _ => return None,
    };
    Some(Token::Zone(hours * 3_600))
}

struct CalendarDate {
    /// The year as written. `None` selects the current year.
    year: Option<u64>,
    month: u64,
    day: u64,
}

struct Clock {
    hour: u64,
    minute: u64,
    second: u64,
    meridian: Option<Meridian>,
}

#[derive(Default)]
struct Fields {
    date: Option<CalendarDate>,
    clock: Option<Clock>,
    /// `true` after a time of day with a colon, a meridian, or at most two digits. A second
    /// one of these is an error.
    timed: bool,
    /// The offset east of UTC, in seconds.
    zone: Option<i64>,
    weekday: bool,
}

impl Fields {
    fn read(&mut self, mut tokens: &[Token]) -> Option<()> {
        use Token::{Colon, Comma, Dash, Month, Now, Slash, Weekday, Zone};
        while !tokens.is_empty() {
            tokens = match *tokens {
                [
                    Token::Number(hour),
                    Colon,
                    Token::Number(minute),
                    Colon,
                    Token::Number(second),
                    ref rest @ ..,
                ] if hour.unsigned() && minute.unsigned() && second.unsigned() => {
                    self.clock(hour, minute, second.magnitude, rest)?
                }
                [
                    Token::Number(hour),
                    Colon,
                    Token::Number(minute),
                    ref rest @ ..,
                ] if hour.unsigned() && minute.unsigned() => self.clock(hour, minute, 0, rest)?,
                [Token::Number(hour), Token::Meridian(_), ..] if hour.unsigned() => {
                    let zero = Number {
                        magnitude: 0,
                        ..hour
                    };
                    self.clock(hour, zero, 0, tokens.get(1..)?)?
                }
                [
                    Token::Number(year),
                    Token::Number(month),
                    Token::Number(day),
                    ref rest @ ..,
                ] if year.unsigned() && month.negative() && day.negative() => {
                    self.date(Some(year.magnitude), month.magnitude, day.magnitude)?;
                    rest
                }
                [
                    Token::Number(first),
                    Slash,
                    Token::Number(second),
                    Slash,
                    Token::Number(third),
                    ref rest @ ..,
                ] if first.unsigned() && second.unsigned() && third.unsigned() => {
                    if first.magnitude > 12 {
                        self.date(Some(first.magnitude), second.magnitude, third.magnitude)?;
                    } else {
                        self.date(Some(third.magnitude), first.magnitude, second.magnitude)?;
                    }
                    rest
                }
                [
                    Token::Number(month),
                    Slash,
                    Token::Number(day),
                    ref rest @ ..,
                ] if month.unsigned() && day.unsigned() => {
                    self.date(None, month.magnitude, day.magnitude)?;
                    rest
                }
                [
                    Token::Number(first),
                    Dash,
                    Month(month),
                    Token::Number(last),
                    ref rest @ ..,
                ] if first.unsigned() && last.negative() => {
                    let (year, day) = if first.digits >= 3 {
                        (first, last)
                    } else {
                        (last, first)
                    };
                    self.date(Some(year.magnitude), month, day.magnitude)?;
                    rest
                }
                [
                    Token::Number(day),
                    Month(month),
                    Token::Number(year),
                    ref rest @ ..,
                ] if day.unsigned() && year.unsigned() => {
                    self.date(Some(year.magnitude), month, day.magnitude)?;
                    rest
                }
                [Token::Number(day), Month(month), ref rest @ ..] if day.unsigned() => {
                    self.date(None, month, day.magnitude)?;
                    rest
                }
                [
                    Month(month),
                    Token::Number(day),
                    Comma,
                    Token::Number(year),
                    ref rest @ ..,
                ] if day.unsigned() && year.unsigned() => {
                    self.date(Some(year.magnitude), month, day.magnitude)?;
                    rest
                }
                [Month(month), Token::Number(day), ref rest @ ..] if day.unsigned() => {
                    self.date(None, month, day.magnitude)?;
                    rest
                }
                [Weekday, ref rest @ ..] => {
                    if std::mem::replace(&mut self.weekday, true) {
                        return None;
                    }
                    match rest {
                        [Comma, rest @ ..] => rest,
                        rest => rest,
                    }
                }
                [Zone(offset), ref rest @ ..] => {
                    self.zone(offset)?;
                    rest
                }
                [Now, ref rest @ ..] => rest,
                [Token::Number(number), ref rest @ ..] if number.unsigned() => {
                    self.bare_number(number)?;
                    rest
                }
                _ => return None,
            };
        }
        Some(())
    }

    /// Record a time of day, then its optional meridian and numeric time zone.
    fn clock<'t>(
        &mut self,
        hour: Number,
        minute: Number,
        second: u64,
        rest: &'t [Token],
    ) -> Option<&'t [Token]> {
        let (meridian, rest) = match rest {
            [Token::Meridian(meridian), rest @ ..] => (Some(*meridian), rest),
            rest => (None, rest),
        };
        if std::mem::replace(&mut self.timed, true) {
            return None;
        }
        self.clock = Some(Clock {
            hour: hour.magnitude,
            minute: minute.magnitude,
            second,
            meridian,
        });
        match rest {
            [Token::Number(offset), rest @ ..] if !offset.unsigned() => {
                // The offset is HHMM, but the minutes can exceed 59: `+0060` is one hour.
                let minutes = (offset.magnitude / 100)
                    .checked_mul(60)?
                    .checked_add(offset.magnitude % 100)?;
                let seconds = i64::try_from(minutes.checked_mul(60)?).ok()?;
                self.zone(if offset.negative() { -seconds } else { seconds })?;
                Some(rest)
            }
            rest => Some(rest),
        }
    }

    /// Record a number without a separator as an hour (`5`) or as hours and minutes (`1230`).
    /// Hours and minutes replace an earlier time of day, and a later time of day replaces them.
    fn bare_number(&mut self, number: Number) -> Option<()> {
        let (hour, minute) = match number.digits {
            0..=2 => {
                if std::mem::replace(&mut self.timed, true) {
                    return None;
                }
                (number.magnitude, 0)
            }
            3 | 4 => (number.magnitude / 100, number.magnitude % 100),
            _ => return None,
        };
        self.clock = Some(Clock {
            hour,
            minute,
            second: 0,
            meridian: None,
        });
        Some(())
    }

    fn date(&mut self, year: Option<u64>, month: u64, day: u64) -> Option<()> {
        if self.date.is_some() {
            return None;
        }
        self.date = Some(CalendarDate { year, month, day });
        Some(())
    }

    fn zone(&mut self, offset: i64) -> Option<()> {
        if self.zone.replace(offset).is_some() {
            return None;
        }
        Some(())
    }

    fn resolve(self, host: &dyn Host) -> Option<u64> {
        let now = host.now().secs;
        if self.date.is_none() && self.clock.is_none() {
            return u64::try_from(now).ok();
        }
        let today = match self.zone {
            Some(offset) => Timestamp::from_second(now.checked_add(offset)?)
                .ok()?
                .to_zoned(TimeZone::UTC),
            None => Timestamp::from_second(now).ok()?.to_zoned(host.time_zone()),
        }
        .date();
        let date = match self.date {
            Some(date) => {
                let year = match date.year {
                    Some(year @ 0..69) => year + 2_000,
                    Some(year @ 69..100) => year + 1_900,
                    Some(year) => year,
                    None => u64::try_from(today.year()).ok()?,
                };
                Date::new(
                    i16::try_from(year).ok()?,
                    i8::try_from(date.month).ok()?,
                    i8::try_from(date.day).ok()?,
                )
                .ok()?
            }
            None => today,
        };
        let time = match self.clock {
            Some(clock) => clock_time(&clock)?,
            None => Time::midnight(),
        };
        let local = DateTime::from_parts(date, time);
        let offset = match self.zone {
            Some(offset) => offset,
            // In a repeated hour, CMake selects the later of the two times.
            None => {
                let zoned = host.time_zone().to_ambiguous_zoned(local).later().ok()?;
                i64::from(zoned.offset().seconds())
            }
        };
        u64::try_from(epoch_seconds(local).checked_sub(offset)?).ok()
    }
}

/// The seconds from the epoch to a civil date and time in UTC, counted as CMake 4.5.1 counts
/// them. The count of whole years makes each fourth year a leap year, but the day in the year
/// follows the Gregorian calendar. Thus from 2101, the result is one day later than the
/// Gregorian time for each century year that is not a Gregorian leap year.
fn epoch_seconds(local: DateTime) -> i64 {
    let year = i64::from(local.year());
    let leap_days = (year - 1).div_euclid(4) - 1969 / 4;
    let days = (year - 1970) * 365 + leap_days + i64::from(local.day_of_year()) - 1;
    let time = i64::from(local.hour()) * 3_600
        + i64::from(local.minute()) * 60
        + i64::from(local.second());
    days * 86_400 + time
}

fn clock_time(clock: &Clock) -> Option<Time> {
    let hour = match clock.meridian {
        None => clock.hour,
        Some(_) if clock.hour > 12 => return None,
        Some(Meridian::Am) => clock.hour % 12,
        Some(Meridian::Pm) => clock.hour % 12 + 12,
    };
    Time::new(
        i8::try_from(hour).ok()?,
        i8::try_from(clock.minute).ok()?,
        i8::try_from(clock.second).ok()?,
        0,
    )
    .ok()
}
