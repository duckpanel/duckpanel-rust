use serde_json::Value;

const WARNING: &str = "duckpanel: ttl must be { months, weeks, days } in whole numbers, adding up to 1 to 3650 days; ignored";
const MAX: u32 = 3650;

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Ttl {
    months: u32,
    weeks: u32,
    days: u32,
}

impl Ttl {
    pub(crate) fn parse(value: &Value) -> Option<Self> {
        let parts = value.as_object()?;
        if parts.is_empty() {
            return None;
        }
        let mut ttl = Self::default();
        for (key, value) in parts {
            let n = value.as_f64()?;
            // Bound individual parts before arithmetic, including for untrusted JSON.
            if n.fract() != 0.0 || !(0.0..=MAX as f64).contains(&n) {
                return None;
            }
            match key.as_str() {
                "months" => ttl.months = n as u32,
                "weeks" => ttl.weeks = n as u32,
                "days" => ttl.days = n as u32,
                _ => return None,
            }
        }
        Some(ttl)
    }

    pub(crate) fn validate(value: &Value, now_ms: i64) -> Result<Self, &'static str> {
        Self::parse(value)
            .filter(|t| (1..=MAX).contains(&t.days_at(now_ms)))
            .ok_or(WARNING)
    }

    pub(crate) fn event_days(self, time_ms: i64) -> u32 {
        self.days_at(time_ms).clamp(1, MAX)
    }

    pub(crate) fn days_at(self, time_ms: i64) -> u32 {
        let fixed = self.weeks * 7 + self.days;
        if self.months == 0 {
            return fixed;
        }
        // Gregorian dates repeat every 400 years. Anchor at 2000-01-01,
        // Unix day 10957. Euclidean division also handles pre-epoch times.
        let mut day = (time_ms.div_euclid(86_400_000) - 10957).rem_euclid(146097) as u32;
        let mut month = 0;
        while day >= month_length(month) {
            day -= month_length(month);
            month += 1;
        }
        // day is zero-based. Clamp only once, in the final month.
        let target = month + self.months;
        let elapsed: u32 = (month..target).map(month_length).sum();
        fixed + elapsed - (day + 1).saturating_sub(month_length(target))
    }
}

fn month_length(month: u32) -> u32 {
    let year = 2000 + month / 12;
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    match month % 12 {
        1 => 28 + u32::from(leap),
        3 | 5 | 8 | 10 => 30,
        _ => 31,
    }
}
