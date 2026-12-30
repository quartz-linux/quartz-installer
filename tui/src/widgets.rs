//! the state behind the two input widgets. drawing is in ui.rs.

#[derive(Debug, Default, Clone)]
pub struct TextField {
    pub value: String,
    /// in characters, not bytes
    pub cursor: usize,
}

impl TextField {
    pub fn with(value: &str) -> Self {
        Self {
            value: value.to_string(),
            cursor: value.chars().count(),
        }
    }

    pub fn set(&mut self, value: &str) {
        *self = Self::with(value);
    }

    fn byte_at(&self, char_index: usize) -> usize {
        self.value
            .char_indices()
            .nth(char_index)
            .map_or(self.value.len(), |(i, _)| i)
    }

    pub fn insert(&mut self, c: char) {
        let at = self.byte_at(self.cursor);
        self.value.insert(at, c);
        self.cursor += 1;
    }

    pub fn backspace(&mut self) {
        if self.cursor > 0 {
            self.cursor -= 1;
            let at = self.byte_at(self.cursor);
            self.value.remove(at);
        }
    }

    pub fn delete(&mut self) {
        if self.cursor < self.value.chars().count() {
            let at = self.byte_at(self.cursor);
            self.value.remove(at);
        }
    }

    pub fn left(&mut self) {
        self.cursor = self.cursor.saturating_sub(1);
    }

    pub fn right(&mut self) {
        self.cursor = (self.cursor + 1).min(self.value.chars().count());
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.value.chars().count();
    }
}

/// a long list narrowed by typing. the value is always one of the items (or the
/// starting value, if the backend's list doesn't have it), so a filter with no
/// matches can't leave the choice empty.
#[derive(Debug, Default, Clone)]
pub struct FilterList {
    pub items: Vec<String>,
    pub filter: String,
    /// indexes into items
    pub matches: Vec<usize>,
    /// index into matches
    pub cursor: usize,
    pub value: String,
}

fn fold(s: &str) -> String {
    // so "new york" finds America/New_York
    s.to_lowercase().replace(['_', '/'], " ")
}

impl FilterList {
    pub fn new(items: Vec<String>, value: &str) -> Self {
        let mut list = Self {
            items,
            value: value.to_string(),
            ..Self::default()
        };
        list.refilter();
        list
    }

    fn refilter(&mut self) {
        let words: Vec<String> = self.filter.split_whitespace().map(fold).collect();
        self.matches = self
            .items
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                let item = fold(item);
                words.iter().all(|w| item.contains(w.as_str()))
            })
            .map(|(i, _)| i)
            .collect();
        match self
            .matches
            .iter()
            .position(|&i| self.items[i] == self.value)
        {
            Some(at) => self.cursor = at,
            None => {
                self.cursor = 0;
                // with a filter typed, the first match becomes the choice. without
                // one the value isn't in the list at all and is left alone.
                if !self.filter.is_empty() {
                    self.take_cursor();
                }
            }
        }
    }

    fn take_cursor(&mut self) {
        if let Some(&i) = self.matches.get(self.cursor) {
            self.value = self.items[i].clone();
        }
    }

    pub fn type_char(&mut self, c: char) {
        self.filter.push(c);
        self.refilter();
    }

    pub fn backspace(&mut self) {
        self.filter.pop();
        self.refilter();
    }

    pub fn clear(&mut self) {
        self.filter.clear();
        self.refilter();
    }

    pub fn move_by(&mut self, delta: isize) {
        if self.matches.is_empty() {
            return;
        }
        let last = self.matches.len() - 1;
        self.cursor = self.cursor.saturating_add_signed(delta).min(last);
        self.take_cursor();
    }

    pub fn first(&mut self) {
        self.move_by(isize::MIN);
    }

    pub fn last(&mut self) {
        self.move_by(isize::MAX);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn zones() -> FilterList {
        let items = [
            "Africa/Cairo",
            "America/New_York",
            "Australia/Perth",
            "Australia/Sydney",
            "UTC",
        ];
        FilterList::new(
            items.iter().map(|s| s.to_string()).collect(),
            "Australia/Sydney",
        )
    }

    #[test]
    fn starts_on_the_default() {
        let list = zones();
        assert_eq!(list.cursor, 3);
        assert_eq!(list.value, "Australia/Sydney");
    }

    #[test]
    fn filter_keeps_the_value_when_it_still_matches() {
        let mut list = zones();
        "aus".chars().for_each(|c| list.type_char(c));
        assert_eq!(list.matches.len(), 2);
        assert_eq!(list.value, "Australia/Sydney");
        assert_eq!(list.cursor, 1);
    }

    #[test]
    fn filter_moves_the_value_to_the_first_match() {
        let mut list = zones();
        "new york".chars().for_each(|c| list.type_char(c));
        assert_eq!(list.value, "America/New_York");
    }

    #[test]
    fn no_matches_keeps_the_value() {
        let mut list = zones();
        "zzz".chars().for_each(|c| list.type_char(c));
        assert!(list.matches.is_empty());
        assert_eq!(list.value, "Australia/Sydney");
        list.move_by(1);
        assert_eq!(list.value, "Australia/Sydney");
        list.clear();
        assert_eq!(list.cursor, 3);
    }

    #[test]
    fn moving_clamps() {
        let mut list = zones();
        list.move_by(10);
        assert_eq!(list.value, "UTC");
        list.first();
        assert_eq!(list.value, "Africa/Cairo");
        list.last();
        assert_eq!(list.value, "UTC");
    }

    #[test]
    fn unknown_default_is_left_alone() {
        let list = FilterList::new(vec!["a".into(), "b".into()], "c");
        assert_eq!(list.value, "c");
    }

    #[test]
    fn text_field_edits_in_the_middle() {
        let mut f = TextField::with("héllo");
        f.left();
        f.left();
        f.backspace();
        assert_eq!(f.value, "hélo");
        f.insert('x');
        assert_eq!(f.value, "héxlo");
        f.home();
        f.delete();
        assert_eq!(f.value, "éxlo");
        f.end();
        f.right();
        assert_eq!(f.cursor, 4);
    }
}
