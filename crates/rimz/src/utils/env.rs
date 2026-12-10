use std::ffi::{OsStr, OsString};

const OFF_VALUES: &[&str] = &["", "0", "false"];

pub fn flag_enabled(name: impl AsRef<OsStr>) -> bool {
    flag_value_enabled(std::env::var_os(name))
}

fn flag_value_enabled(value: Option<OsString>) -> bool {
    value.is_some_and(|value| {
        let value = value.to_string_lossy();
        !OFF_VALUES.contains(&value.trim().to_ascii_lowercase().as_str())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn value_of(raw: Option<&str>) -> Option<OsString> {
        raw.map(OsString::from)
    }

    #[test]
    fn off_values_and_an_unset_variable_read_as_off() {
        for raw in ["", "0", "false", "False", "FALSE", " 0 "] {
            assert!(
                !flag_value_enabled(value_of(Some(raw))),
                "`{raw}` should not enable a flag"
            );
        }
        assert!(!flag_value_enabled(None));
    }

    #[test]
    fn any_other_value_reads_as_on() {
        for raw in ["1", "true", "yes", "on", "cache-only"] {
            assert!(
                flag_value_enabled(value_of(Some(raw))),
                "`{raw}` should enable a flag"
            );
        }
    }
}
