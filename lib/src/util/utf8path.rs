//! UTF-8 path normalization helpers.

use camino::{Utf8Component, Utf8Path, Utf8PathBuf};

#[inline]
pub(crate) fn normalize_utf8path(path: impl AsRef<Utf8Path>) -> Utf8PathBuf {
    let mut buf = Utf8PathBuf::new();
    for c in path.as_ref().components() {
        match c {
            Utf8Component::Prefix(_) => buf = Utf8PathBuf::from(&c),
            Utf8Component::RootDir | Utf8Component::Normal(_) => buf.push(c),
            Utf8Component::CurDir => (),
            Utf8Component::ParentDir => match buf.components().next_back() {
                Some(Utf8Component::Normal(_)) => {
                    buf.pop();
                }
                Some(Utf8Component::ParentDir) | None => buf.push(c),
                Some(Utf8Component::RootDir | Utf8Component::Prefix(_)) => {}
                Some(Utf8Component::CurDir) => unreachable!("normalized path must not contain '.'"),
            },
        }
    }
    buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize() {
        assert_eq!("", normalize_utf8path(""));
        assert_eq!("a.txt", normalize_utf8path("a.txt"));
        assert_eq!("/a.txt", normalize_utf8path("/a.txt"));
        assert_eq!("a.txt", normalize_utf8path("./a.txt"));
        assert_eq!("a.txt", normalize_utf8path("a/../a.txt"));
        assert_eq!("a.txt", normalize_utf8path("a/b/../../a.txt"));
        assert_eq!("../a.txt", normalize_utf8path("../a.txt"));
        assert_eq!("../..", normalize_utf8path("../.."));
        assert_eq!("../../a.txt", normalize_utf8path("../../a.txt"));
        assert_eq!("../a.txt", normalize_utf8path("a/../../a.txt"));
        assert_eq!("a/a.txt", normalize_utf8path("a/b/./../a.txt"));
        assert_eq!("/", normalize_utf8path("/"));
        assert_eq!("/a/b", normalize_utf8path("/a//b///"));
        assert_eq!("a/b", normalize_utf8path("a//b///"));
        assert_eq!("a/b", normalize_utf8path("a/b/"));
        assert_eq!("a", normalize_utf8path("a/."));
        assert_eq!("", normalize_utf8path("."));
        assert_eq!("..", normalize_utf8path(".."));
        assert_eq!("/", normalize_utf8path("/.."));
    }
}
