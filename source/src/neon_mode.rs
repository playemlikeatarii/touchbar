/// Fn cycles only on press in NEON mode. Stock configs retain hold behavior.
pub fn on_fn(active: usize, count: usize, toggle: bool, pressed: bool) -> usize {
    if count == 0 { return 0; }
    if toggle {
        if pressed { (active + 1) % count } else { active.min(count - 1) }
    } else if pressed { 1.min(count - 1) } else { 0 }
}

/// Ordinary SVG refreshes preserve the manual selection. Only a new request
/// serial from an application change is allowed to override it.
pub fn after_reload(active: usize, count: usize, old_serial: u64,
                    new_serial: u64, requested: usize) -> usize {
    if count == 0 { return 0; }
    if old_serial != new_serial { requested.min(count - 1) }
    else { active.min(count - 1) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test] fn cycles_five_modes_without_hold() {
        let mut mode = 0;
        for expected in [1, 2, 3, 4, 0] {
            mode = on_fn(mode, 5, true, true);
            assert_eq!(mode, expected);
            mode = on_fn(mode, 5, true, false);
            assert_eq!(mode, expected);
        }
    }
    #[test] fn stock_hold_still_works() {
        assert_eq!(on_fn(0, 2, false, true), 1);
        assert_eq!(on_fn(1, 2, false, false), 0);
    }
    #[test] fn refresh_does_not_reset_fn_mode() {
        assert_eq!(after_reload(3, 5, 7, 7, 0), 3);
    }
    #[test] fn app_request_applies_once() {
        assert_eq!(after_reload(3, 5, 7, 8, 4), 4);
        assert_eq!(after_reload(2, 5, 8, 8, 4), 2);
    }
    #[test] fn removed_layers_clamp_safely() {
        assert_eq!(after_reload(4, 2, 1, 1, 4), 1);
        assert_eq!(after_reload(0, 2, 1, 2, 9), 1);
    }
}

/// Complete a touch by consuming its tracking entry. A plain get() leaves
/// touches nonempty forever, blocking Fn and deferred config reloads.
pub fn take_touch<K: std::hash::Hash + Eq>(
    contacts: &mut std::collections::HashMap<K, (usize, usize)>, slot: &K,
) -> Option<(usize, usize)> {
    contacts.remove(slot)
}

#[cfg(test)]
mod touch_tests {
    use super::*;
    #[test] fn release_then_fn_changes_panel() {
        let mut contacts = std::collections::HashMap::new();
        contacts.insert(Some(0), (2, 0));
        assert!(!contacts.is_empty());
        assert_eq!(take_touch(&mut contacts, &Some(0)), Some((2, 0)));
        assert!(contacts.is_empty());
        assert_eq!(on_fn(2, 5, true, true), 3);
        assert_eq!(take_touch(&mut contacts, &Some(0)), None);
    }
    #[test] fn cancel_one_slot_keeps_other_contact() {
        let mut contacts = std::collections::HashMap::new();
        contacts.insert(Some(0), (0, 1));
        contacts.insert(Some(1), (0, 2));
        assert_eq!(take_touch(&mut contacts, &Some(0)), Some((0, 1)));
        assert_eq!(contacts.len(), 1);
        assert_eq!(take_touch(&mut contacts, &Some(1)), Some((0, 2)));
        assert!(contacts.is_empty());
    }
}
