pub fn plural(count: u32, noun: &str) -> String {
    let ending = if count == 1 { "" } else { "s" };
    format!("{count} {noun}{ending}")
}

#[cfg(test)]
mod tests {
    use super::plural;

    #[test]
    fn only_one_is_singular() -> Result<(), String> {
        struct Report {
            counted: [String; 3],
        }

        fn produce() -> Report {
            Report {
                counted: [plural(0, "like"), plural(1, "like"), plural(2, "like")],
            }
        }

        fn assert_report(Report { counted }: Report) -> Result<(), String> {
            if counted != ["0 likes", "1 like", "2 likes"] {
                return Err(format!("unexpected endings: {counted:?}"));
            }
            Ok(())
        }

        assert_report(produce())
    }
}
