use library::config::Choice;

pub fn resolution_choices(current: Option<u32>) -> Vec<Choice<Option<u32>>> {
    let mut heights = vec![None, Some(1080), Some(720)];
    // The config file can hold another height, which must not look like one of these.
    if !heights.contains(&current) {
        heights.push(current);
    }
    let choices = heights.into_iter().map(|value| Choice {
        value,
        title: value.map_or("Native".into(), |height| format!("{height}p")),
    });
    choices.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn another_saved_resolution_stays_selectable() {
        assert_eq!(resolution_choices(Some(1080)).len(), 3);
        let choices = resolution_choices(Some(1440));
        assert_eq!(choices.last().unwrap().title, "1440p");
    }
}
