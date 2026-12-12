//! 文件预览不碰界面的部分：判断读到的文件能怎么显示（文本、图片，或者只能给一句说明），
//! 给文本做语法高亮，把一行文字换成画在屏幕上的样子（制表符展开、过长截断），以及把 Markdown
//! 解析成块结构、认出里面的链接指向哪儿。
//!
//! 高亮的结果只说用调色板里的哪种颜色（ANSI 16 色的序号或默认前景色）、粗体还是斜体，
//! 由界面按当前终端主题换成实际的颜色，换主题时不必重新高亮。

mod highlight;
mod line;
mod load;
mod markdown;

pub use highlight::{Color, Span, Style, highlight};
pub use line::{DisplayLine, TAB_WIDTH, display_line, display_width, source_offset};
pub use load::{Content, ImageFormat, MAX_IMAGE_BYTES, MAX_LINES, MAX_TEXT_BYTES, Text, decode, image_format, limit};
pub use markdown::{
    Alert, Align, Block, Footnote, Image, Inline, InlineStyle, LinkTarget, ListItem, is_markdown, link_target,
    parse_markdown,
};
