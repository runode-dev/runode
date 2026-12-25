//! 转正画面和把点按换回转正之前的画面，两边要对得上。

use runode_simulator::Turn;

/// 转正以后左上角的那一点，在转正之前的画面里是哪个角。
#[test]
fn the_top_left_corner_maps_back() {
    let corners = [Turn::None, Turn::Left, Turn::Right, Turn::Half].map(|turn| turn.undo((0., 0.)));
    assert_eq!(corners, [(0., 0.), (1., 0.), (0., 1.), (1., 1.)]);
}

/// 转正以后往右走，逆时针转正的在原来的画面里是往下，顺时针转正的是往上。
#[test]
fn moving_right_follows_the_turn() {
    assert_eq!(Turn::Left.undo((0.25, 0.)), (1., 0.25));
    assert_eq!(Turn::Right.undo((0.25, 0.)), (0., 0.75));
    assert!(Turn::Left.swaps_sides() && Turn::Right.swaps_sides());
    assert!(!Turn::None.swaps_sides() && !Turn::Half.swaps_sides());
}
