use std::path::Path;
use std::path::PathBuf;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(PathBuf);

impl RelPath {
    pub fn parse(raw: &str) -> Result<Self, RelPathError> {
        Self::from_components(raw.split('/'))
    }

    pub fn from_components<I, S>(components: I) -> Result<Self, RelPathError>
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let mut path = PathBuf::new();
        for raw in components {
            for component in raw.as_ref().split('/') {
                if component.contains('\0') || component == ".." {
                    return Err(RelPathError::Unsafe);
                }
                if component.is_empty() || component == "." {
                    continue;
                }
                path.push(component);
            }
        }
        if path.as_os_str().is_empty() {
            Err(RelPathError::Empty)
        } else {
            Ok(Self(path))
        }
    }

    pub fn as_path(&self) -> &Path {
        &self.0
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RelPathError {
    #[error("empty path")]
    Empty,
    #[error("unsafe path")]
    Unsafe,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn s_rel_path_table() {
        #[rustfmt::skip]
        let cases: &[(&str, Result<&str, RelPathError>)] = &[
            ("movie.mp4", Ok("movie.mp4")),
            ("dir/movie.mp4", Ok("dir/movie.mp4")),
            ("a/b/c", Ok("a/b/c")),
            ("", Err(RelPathError::Empty)),
            ("/abs.mp4", Ok("abs.mp4")),
            ("..", Err(RelPathError::Unsafe)),
            ("a/../b", Err(RelPathError::Unsafe)),
            ("a/..", Err(RelPathError::Unsafe)),
            ("../a", Err(RelPathError::Unsafe)),
            ("a\0b.mp4", Err(RelPathError::Unsafe)),
            (concat!("a/", "/b"), Ok(concat!("a/", "b"))),
            ("./a", Ok("a")),
            ("a/", Ok("a")),
            ("a\\b.mp4", Ok("a\\b.mp4")),
            ("...", Ok("...")),
            ("a..b/c", Ok("a..b/c")),
        ];
        for (index, (input, expected)) in cases.iter().enumerate() {
            let actual = RelPath::parse(input);
            match expected {
                Ok(expected) => assert_eq!(
                    actual.unwrap().as_path(),
                    Path::new(expected),
                    "row {}",
                    index + 1
                ),
                Err(expected) => assert_eq!(actual.unwrap_err(), *expected, "row {}", index + 1),
            }
        }
    }
}
