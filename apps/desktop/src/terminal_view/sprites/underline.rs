//! 不是一条直线的下划线：双线、波浪线、点线和虚线。一格画一段，相邻的格子接得上。

use runode_types::frame::Underline;

use super::{
    Metrics, Shape,
    geometry::{band, cubic, rect},
};

/// 一格里的下划线，`m.thickness` 是线的粗细；没有下划线和一条直线的不在这里画，返回空。
pub fn underline(style: Underline, m: Metrics) -> Vec<Shape> {
    let (w, h, t) = (m.width as i32, m.height as i32, m.thickness as i32);
    let mut out = Vec::new();
    match style {
        Underline::None | Underline::Single => {}
        Underline::Double => {
            rect(&mut out, 0, h - 3 * t, w, h - 2 * t, 0xff);
            rect(&mut out, 0, h - t, w, h, 0xff);
        }
        Underline::Curly => {
            let (wf, tf) = (w as f32, t as f32);
            let (top, bottom) = (h as f32 - 3. * tf, h as f32 - tf);
            // 从波峰画到波峰：两端是平的，和左右两格的波严丝合缝。
            let mut points = vec![[0., top]];
            cubic(&mut points, [wf / 4., top], [wf / 4., bottom], [wf / 2., bottom]);
            cubic(&mut points, [wf * 3. / 4., bottom], [wf * 3. / 4., top], [wf, top]);
            band(&points, -tf / 2., tf / 2., &mut out);
        }
        Underline::Dotted => {
            let dots = (w / (2 * t)).max(1);
            for x in (0..dots).map(|i| i * w / dots) {
                rect(&mut out, x, h - 2 * t, (x + t).min(w), h - t, 0xff);
            }
        }
        // 两头各三分之一，和邻格的连成一段。
        Underline::Dashed => {
            rect(&mut out, 0, h - 2 * t, w / 3, h - t, 0xff);
            rect(&mut out, w - w / 3, h - 2 * t, w, h - t, 0xff);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal_view::sprites::testing::{art_of, metrics};

    /// 一格底下几行的样子。
    fn bottom(style: Underline) -> String {
        let art = art_of(&underline(style, metrics(12, 20, 1)), metrics(12, 20, 1));
        art.lines().skip(16).collect::<Vec<_>>().join("\n")
    }

    #[test]
    fn each_style_has_its_own_shape() {
        assert_eq!(bottom(Underline::Double), "............\n############\n............\n############");
        assert_eq!(bottom(Underline::Dotted), "............\n............\n#.#.#.#.#.#.\n............");
        assert_eq!(bottom(Underline::Dashed), "............\n............\n####....####\n............");
        assert_eq!(bottom(Underline::Curly), "............\n###......###\n...######...\n............");
        assert!(underline(Underline::Single, metrics(12, 20, 1)).is_empty());
    }
}
