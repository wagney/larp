//! `LARP_LOW_ROOM_MB` unset (moesuito-dev/larp#3): nothing is held, so a
//! boot keeps the address space it has without the switch.

use larp_hle::modules::low_room;

#[test]
fn unset_holds_nothing() {
    // SAFETY: the only test of this binary, before any thread reads it.
    unsafe { std::env::remove_var(low_room::SWITCH) };
    let before = low_room::largest_free();
    low_room::hold();
    assert!(!low_room::on());
    assert_eq!(
        low_room::largest_free(),
        before,
        "no room taken with the switch unset"
    );
}
