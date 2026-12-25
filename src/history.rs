//! Earlier runs, as text and as JSON.

use std::fmt::Write;

use jiff::Timestamp;

use crate::text;

/// One earlier run on a line, with a line for every problem.
pub(crate) fn line(time: i64, report: &str, json: bool) -> String {
    let time = Timestamp::from_second(time).map_or_else(|_| String::new(), |time| time.to_string());
    let mut report: serde_json::Value = serde_json::from_str(report).unwrap_or_default();
    if json {
        report["run"] = time.into();
        return format!("{report}\n");
    }
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_owned();
    let number = |value: &serde_json::Value| value.as_u64().unwrap_or_default();
    let mut line = format!(
        "{} UTC  {:<10}  {} {}  {}",
        time.get(..16).unwrap_or_default().replace('T', " "),
        text(&report["outcome"]),
        text(&report["tool"]),
        text(&report["repository"]),
        text(&report["series"])
    );
    if report["restored"].is_object() {
        let files = number(&report["restored"]["files"]);
        let _ = write!(line, "  {} restored", text::count(files, "file", "files"));
    }
    if report["coverage"].is_object() {
        let share = text::percent(
            number(&report["coverage"]["files"]),
            number(&report["snapshot"]["files"]),
        );
        let _ = write!(line, ", {share}% came back at least once");
    }
    for problem in report["problems"].as_array().into_iter().flatten() {
        let _ = write!(line, "\n    {}", text(&problem["message"]));
    }
    line + "\n"
}

#[cfg(test)]
mod tests {
    use super::*;

    const REPORT: &str = r#"{"outcome":"failed","tool":"borg","repository":"/b","series":"home-*","snapshot":{"files":200},"restored":{"files":1},"coverage":{"files":50},"problems":[{"message":"it is too old"}]}"#;

    #[test]
    fn a_run_is_a_line_and_a_problem_one_below() {
        assert_eq!(
            line(1_798_173_026, REPORT, false),
            "2026-12-25 04:30 UTC  failed      borg /b  home-*  1 file restored, 25% came back at least once\n    it is too old\n"
        );
        assert!(line(1_798_173_026, REPORT, true).contains(r#""run":"2026-12-25T04:30:26Z""#));
        assert_eq!(line(0, "damaged", false).lines().count(), 1);
    }
}
