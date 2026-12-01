//! `:schedule`: sending the composer's message later, as Telegram's
//! scheduled messages do. The time is typed in the words of the prompt
//! (`18:30`, `2026-12-31 09:00` or `+45`), always in local time.

use chrono::{DateTime, Duration, Local, NaiveDateTime, NaiveTime, TimeZone};

use crate::lang;

/// The unix time `input` names, counting from `now`: `HH:MM` for the next
/// such time, later today or tomorrow; `YYYY-MM-DD HH:MM` for a moment
/// named in full; or `+N` for N minutes from now. Words in none of these
/// forms, or a time already past, are an error for the status bar.
pub fn parse(input: &str, now: DateTime<Local>) -> Result<i32, String> {
    let wrong = || {
        lang::f(
            "Send times are like 18:30, 2026-12-31 09:00 or +45 minutes, not \"{input}\"",
            &[("input", &input)],
        )
    };
    let past = || lang::t("That time has already passed").to_string();
    let input = input.trim();
    // A local wall-clock moment: the first one there is, should an hour
    // the clocks skipped or repeated make the words name two or none.
    let local = |moment: NaiveDateTime| {
        Local
            .from_local_datetime(&moment)
            .earliest()
            .ok_or_else(wrong)
    };
    let when = if let Some(minutes) = input.strip_prefix('+') {
        let minutes: i64 = minutes.trim().parse().map_err(|_| wrong())?;
        if minutes < 1 {
            return Err(wrong());
        }
        now + Duration::minutes(minutes)
    } else if let Ok(time) = NaiveTime::parse_from_str(input, "%H:%M") {
        let today = local(now.date_naive().and_time(time))?;
        if today > now {
            today
        } else {
            local((now.date_naive() + Duration::days(1)).and_time(time))?
        }
    } else {
        let moment = NaiveDateTime::parse_from_str(input, "%Y-%m-%d %H:%M").map_err(|_| wrong())?;
        local(moment)?
    };
    if when <= now {
        return Err(past());
    }
    i32::try_from(when.timestamp()).map_err(|_| wrong())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Noon of a day, wherever the tests run.
    fn now() -> DateTime<Local> {
        Local
            .with_ymd_and_hms(2026, 11, 28, 12, 0, 0)
            .single()
            .unwrap()
    }

    /// The (year, month, day, hour, minute) of a unix time, in local time.
    fn shown(at: i32) -> (i32, u32, u32, u32, u32) {
        use chrono::Datelike;
        use chrono::Timelike;
        let at = Local.timestamp_opt(at as i64, 0).single().unwrap();
        (at.year(), at.month(), at.day(), at.hour(), at.minute())
    }

    #[test]
    fn a_clock_time_later_today_is_today() {
        let at = parse("18:30", now()).unwrap();
        assert_eq!(shown(at), (2026, 11, 28, 18, 30));
    }

    #[test]
    fn a_clock_time_already_past_is_tomorrow() {
        let at = parse("09:00", now()).unwrap();
        assert_eq!(shown(at), (2026, 11, 29, 9, 0));
    }

    #[test]
    fn a_clock_time_of_this_minute_counts_as_past() {
        let at = parse("12:00", now()).unwrap();
        assert_eq!(shown(at), (2026, 11, 29, 12, 0));
    }

    #[test]
    fn a_full_date_and_time_is_that_moment() {
        let at = parse("2026-12-31 09:00", now()).unwrap();
        assert_eq!(shown(at), (2026, 12, 31, 9, 0));
    }

    #[test]
    fn a_full_date_and_time_already_past_is_an_error() {
        assert_eq!(
            parse("2026-11-28 11:59", now()),
            Err(lang::t("That time has already passed").to_string())
        );
        assert!(parse("2020-01-01 00:00", now()).is_err());
    }

    #[test]
    fn minutes_from_now() {
        assert_eq!(
            parse("+45", now()).unwrap(),
            (now() + Duration::minutes(45)).timestamp() as i32
        );
        assert_eq!(
            parse("+1", now()).unwrap(),
            (now() + Duration::minutes(1)).timestamp() as i32
        );
    }

    #[test]
    fn anything_else_is_an_error() {
        for input in [
            "",
            "+",
            "+0",
            "+-5",
            "+1.5",
            "25:00",
            "12:60",
            "2026-13-01 10:00",
            "soon",
            "18:30:00",
        ] {
            assert!(parse(input, now()).is_err(), "{input:?}");
        }
    }
}
