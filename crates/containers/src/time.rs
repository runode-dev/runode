//! docker 和 kubectl 写的时间换成 Unix 秒。

/// 解 `2026-12-26T07:23:47.12Z` 和 docker 列表里的 `2026-12-26 15:22:45 +0800 +08`；解不了时为空。
pub(crate) fn unix(text: &str) -> Option<i64> {
    let (date, rest) = text.split_at_checked(10)?;
    let (clock, zone) = rest.get(1..)?.split_at_checked(8)?;
    let mut date = date.splitn(3, '-').map(str::parse::<i64>);
    let (year, month, day) = (date.next()?.ok()?, date.next()?.ok()?, date.next()?.ok()?);
    let mut clock = clock.splitn(3, ':').map(str::parse::<i64>);
    let (hour, minute, second) = (clock.next()?.ok()?, clock.next()?.ok()?, clock.next()?.ok()?);
    // 小数的秒丢掉，后面是 `Z`、`+08:00` 或 ` +0800 +08`。
    let zone = zone.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit()).trim_start();
    let offset = match zone.as_bytes().first() {
        Some(sign @ (b'+' | b'-')) => {
            let digits: String = zone[1..].chars().filter(|&c| c != ':').take(4).collect();
            let digits: i64 = digits.parse().ok()?;
            let seconds = (digits / 100 * 60 + digits % 100) * 60;
            if *sign == b'-' { -seconds } else { seconds }
        }
        _ => 0,
    };
    // 从公历的日期算天数：把三月当一年的头一个月，闰日就落在年末。
    let (year, month) = if month > 2 { (year, month - 3) } else { (year - 1, month + 9) };
    let days =
        year * 365 + year.div_euclid(4) - year.div_euclid(100) + year.div_euclid(400) + (month * 153 + 2) / 5 + day
            - 1
            - 719_468;
    Some(days * 86_400 + hour * 3_600 + minute * 60 + second - offset)
}

#[cfg(test)]
mod tests {
    use super::unix;

    #[test]
    fn reads_both_ways_of_writing_a_time() {
        assert_eq!(unix("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(unix("2026-12-26T07:22:45Z"), Some(1_798_269_765));
        assert_eq!(unix("2026-12-26T07:22:45.692937957Z"), Some(1_798_269_765));
        assert_eq!(unix("2026-12-26 15:22:45 +0800 +08"), Some(1_798_269_765));
        assert_eq!(unix("2024-02-29T00:00:00-01:30"), Some(1_709_170_200));
        assert_eq!(unix("N/A"), None);
        assert_eq!(unix(""), None);
    }
}
