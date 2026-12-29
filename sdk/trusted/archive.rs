pub fn symbols(text: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    let mut member = "";
    text.lines().filter_map(move |line| {
        if let Some(name) = line.strip_suffix(':') {
            member = name;
            return None;
        }
        let mut words = line.split_whitespace();
        words.next()?;
        let (kind, name) = (words.next()?, words.next()?);
        words.next().is_none().then_some((member, kind, name))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn keeps_each_symbol_with_its_archive_member() {
        let listing = "a.o:\n00000000 T first\n        U missing\n\nb.o:\n00000004 D second\n";
        assert_eq!(symbols(listing).collect::<Vec<_>>(), [("a.o", "T", "first"), ("b.o", "D", "second")]);
    }
}
