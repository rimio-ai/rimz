use std::path::{Path, PathBuf};

pub fn normalize_path_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unpoppable_parent_is_dropped() {
        assert_eq!(normalize_path_lexical(Path::new("../x")), Path::new("x"));
        assert_eq!(
            normalize_path_lexical(Path::new("/a/../../x")),
            Path::new("/x")
        );
    }
}
