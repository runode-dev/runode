//! 帧：把 libghostty 的 render state 复制进 `Frame`，叠上选区、搜索高亮和光标的颜色，带上
//! 屏幕上的 Kitty 图片。

use std::{
    sync::LazyLock,
    time::{Duration, Instant},
};

use libghostty_vt::{
    error::{Error, Result},
    render::{
        CellIterator, Dirty, ImageIterator, ImageLayer as VtImageLayer, ImageProtocol, Overscan, RenderState,
        RowIterator, Snapshot, keys,
    },
    screen::CellWide,
    style::{self, StyleColor},
    terminal::{CursorStyle, Terminal},
    value::MultiSource,
};
use runode_types::{
    color::{Rgb, TerminalColor},
    frame::{Attrs, Cell, Cursor, CursorShape, Frame, FrameImage, ImageLayer, Underline},
    theme,
};

use super::{SYNC_OUTPUT_TIMEOUT, Session, search::search_highlights};
use crate::{
    convert::rgb,
    vt::{KITTY_PLACEHOLDER, log_err},
};

/// 把 libghostty 的 render state 复制进 `Frame`。和 render-hold 回调共用，
/// 因为同步更新一开始，回调就要立即截下当前帧。
pub(super) struct Renderer {
    render_state: RenderState<'static>,
    row_it: RowIterator<'static>,
    cell_it: CellIterator<'static>,
    images: Images,
    pub(super) frame: Frame,
    /// 配置的选区颜色；没配时选区反色显示。
    pub(super) selection_bg: Option<TerminalColor>,
    pub(super) selection_fg: Option<TerminalColor>,
    /// 配置的光标颜色。固定色已交给 VT 作默认光标色，这里只用来解析跟随单元格的两种。
    pub(super) cursor_color: Option<TerminalColor>,
    /// 配置的光标下文字颜色；没配时用背景色。
    pub(super) cursor_text: Option<TerminalColor>,
    /// 视口里的搜索匹配，按行切成段。
    highlights: Vec<Highlight>,
    /// 搜索匹配的颜色：普通匹配和选中匹配各一对（背景、文字）。
    pub(super) search_colors: [(TerminalColor, TerminalColor); 2],
    /// 高亮或颜色变了，下一次刷新不能只画脏行。
    pub(super) force_full: bool,
}

/// 视口第 `y` 行从 `x0` 到 `x1`（含）的一段搜索匹配。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Highlight {
    pub(super) y: u16,
    pub(super) x0: u16,
    pub(super) x1: u16,
    pub(super) selected: bool,
}

impl Session {
    /// 运行中的程序是否正为同步更新冻结屏幕；即使没有新输出，
    /// 过了 `SYNC_OUTPUT_TIMEOUT` 视图也必须重绘。
    pub fn render_held(&self) -> bool {
        self.held_since.get().is_some()
    }

    /// 取出最新的帧，让绘制方能同时持有其他可变状态。用完用 `restore_frame` 放回。
    pub fn take_frame(&mut self) -> Frame {
        self.sync_frame();
        std::mem::take(&mut self.renderer.borrow_mut().frame)
    }

    pub fn restore_frame(&mut self, frame: Frame) {
        self.renderer.borrow_mut().frame = frame;
    }

    /// 帧里一块图片（`FrameImage::id`、`FrameImage::generation`）的像素：宽、高和逐行存放的
    /// 8 位 RGBA，每次调用复制一份。图片已经换了版本或删了时为 `None`，下一帧会带上新的。
    pub fn image_rgba(&self, id: u32, generation: u64) -> Option<(u32, u32, Vec<u8>)> {
        let graphics = self.terminal.kitty_graphics().ok()?;
        let image = graphics.image(id).filter(|image| image.generation().ok() == Some(generation))?;
        let rgba = crate::vt::image_rgba(&image)?.into_owned();
        Some((image.width().ok()?, image.height().ok()?, rgba))
    }

    pub fn frame(&mut self) -> std::cell::Ref<'_, Frame> {
        self.sync_frame();
        std::cell::Ref::map(self.renderer.borrow(), |r| &r.frame)
    }

    fn sync_frame(&mut self) {
        if let Some(since) = self.held_since.get() {
            if since.elapsed() < SYNC_OUTPUT_TIMEOUT {
                return;
            }
            // 程序崩溃或忘了释放时，不能让屏幕永远冻结：超时后照常画，这次冻结就不管了，等程序
            // 关掉再重新开始冻结（render-hold 回调）时再遵守。VT 里的 mode 2026 不动：界面这份
            // VT 只跟着字节流变，和宿主那份保持一致。
            self.held_since.set(None);
        }
        let highlights = match &mut self.search {
            Some(search) => log_err("search highlights", search_highlights(search, &self.terminal)).unwrap_or_default(),
            None => Vec::new(),
        };
        // 动画按界面这份 VT 自己的钟换帧：换的只是要画的像素，宿主那份 VT 不跟着换。
        let now = animation_clock();
        let ticked = self.terminal.kitty_graphics().and_then(|mut graphics| graphics.tick_animation(now));
        let next_image_frame = log_err("advance image animations", ticked).flatten();
        let mut renderer = self.renderer.borrow_mut();
        if renderer.highlights != highlights {
            renderer.highlights = highlights;
            renderer.force_full = true;
        }
        if let Err(err) = renderer.refresh(&self.terminal) {
            tracing::warn!("render state update failed: {err}");
        }
        let frame = &mut renderer.frame;
        frame.scroll_offset = if frame.above.is_empty() { 0. } else { self.scroll_offset };
        frame.next_image_frame = next_image_frame.map(|due| Duration::from_millis(due.saturating_sub(now)));
    }
}

/// 图片动画用的钟：进程里第一次用到时起算的毫秒数。
fn animation_clock() -> u64 {
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);
    START.elapsed().as_millis() as u64
}

impl Renderer {
    pub(super) fn new() -> Result<Self> {
        let mut render_state = RenderState::new()?;
        // 多取视口上面一行：平滑滚动时画面往下错开，顶上要露出它的一部分。
        render_state.set_overscan(Overscan { above: 1, below: 0 })?;
        Ok(Self {
            render_state,
            row_it: RowIterator::new()?,
            cell_it: CellIterator::new()?,
            images: Images { it: ImageIterator::new()?, list: None },
            frame: Frame::default(),
            selection_bg: None,
            selection_fg: None,
            cursor_color: None,
            cursor_text: None,
            highlights: Vec::new(),
            // 应用配置之前用默认配色里的搜索高亮。
            search_colors: {
                use theme::{SEARCH_BACKGROUND, SEARCH_FOREGROUND, SEARCH_SELECTED_BACKGROUND};
                [
                    (TerminalColor::Rgb(SEARCH_BACKGROUND), TerminalColor::Rgb(SEARCH_FOREGROUND)),
                    (TerminalColor::Rgb(SEARCH_SELECTED_BACKGROUND), TerminalColor::Rgb(SEARCH_FOREGROUND)),
                ]
            },
            force_full: false,
        })
    }

    pub(super) fn refresh(&mut self, terminal: &Terminal<'_>) -> Result<()> {
        let snapshot = self.render_state.update(terminal)?;
        let dirty = snapshot.dirty()?;
        let cols = snapshot.cols()?;
        let rows = snapshot.rows()?;
        let colors = snapshot.colors()?;
        let background = rgb(colors.background);
        let foreground = rgb(colors.foreground);

        // VT 里的光标色（配置的固定色，或程序用 OSC 12 设的）优先。
        let cursor_colors =
            (colors.cursor.map(|color| TerminalColor::Rgb(rgb(color))).or(self.cursor_color), self.cursor_text);

        let frame = &mut self.frame;
        let reshaped = frame.cols != cols || frame.rows != rows;
        let recolored = frame.background != background || frame.foreground != foreground;
        if dirty == Dirty::Clean && !reshaped && !recolored && !self.force_full {
            // 只改光标形状或闪烁（DECSCUSR、DEC 模式 12）不会让 render state 变脏，光标要每次都重读。
            frame.cursor = read_cursor(&snapshot, frame, cursor_colors)?;
            // 动画换帧只换图片的像素，render state 不变脏。
            return self.images.refresh(&snapshot, terminal, &mut frame.images);
        }
        if reshaped {
            frame.cols = cols;
            frame.rows = rows;
            frame.cells = vec![Cell::default(); usize::from(cols) * usize::from(rows)];
        }
        // 视口上面那一行这次有没有取到；刚出现时它的脏标记不一定反映我们这边是空的，要整行读。
        let above_len = if snapshot.overscan()?.above > 0 { usize::from(cols) } else { 0 };
        let above_fresh = frame.above.len() != above_len;
        if above_fresh {
            frame.above = vec![Cell::default(); above_len];
        }
        frame.background = background;
        frame.foreground = foreground;
        let full = dirty == Dirty::Full || reshaped || recolored || std::mem::take(&mut self.force_full);

        let mut row_it = self.row_it.update(&snapshot)?;
        while let Some(row) = row_it.next() {
            // 视口里的行从 0 数，视口上面那一行是 -1。
            let y = row.viewport_y()?;
            if y >= i32::from(rows) {
                break;
            }
            let cells = match usize::try_from(y) {
                Ok(y) => &mut frame.cells[y * usize::from(cols)..(y + 1) * usize::from(cols)],
                Err(_) => &mut frame.above[..],
            };
            if cells.is_empty() {
                continue;
            }
            if full || (y < 0 && above_fresh) || row.dirty()? {
                let selection = row.selection()?;
                // 这一行的高亮先挑出来，每一格只在它们里面找。
                let highlights: Vec<&Highlight> = self.highlights.iter().filter(|h| i32::from(h.y) == y).collect();
                let mut cell_it = self.cell_it.update(row)?;
                let mut x = 0usize;
                while let Some(cell) = cell_it.next() {
                    if x >= usize::from(cols) {
                        break;
                    }
                    let out = &mut cells[x];
                    // 每个脏格子都要读，批量读比逐个 getter 少几次 FFI。背景色单独读：格子没有背景色时，
                    // 带着它的整批都算失败。
                    let (Some(raw), Some(has_styling), Some(style), Some(len)) =
                        cell.get_multi::<(keys::RawCell, keys::HasStyling, keys::Style, keys::GraphemesLen)>(
                            Default::default(),
                        )?
                    else {
                        return Err(Error::InvalidValue);
                    };
                    if len == 0 {
                        out.text.clear();
                    } else {
                        cell.graphemes_utf8(&mut out.text)?;
                    }
                    let wide = raw.wide()?;
                    // Kitty 的 Unicode 占位符只标出虚拟放置的图片画在哪几格，字符本身（连同记行列的
                    // 组合附加符）不画；图片没加载上时这几格也是空白。
                    if out.text.starts_with(KITTY_PLACEHOLDER) {
                        out.text.clear();
                    }
                    out.wide = wide == CellWide::Wide;
                    out.spacer = matches!(wide, CellWide::SpacerTail | CellWide::SpacerHead);
                    let mut fg = foreground;
                    let mut bg = cell.bg_color()?.map(rgb);
                    out.attrs = Attrs::default();
                    out.underline_color = None;
                    if has_styling {
                        let lookup = |color| match color {
                            StyleColor::None => None,
                            StyleColor::Palette(index) => Some(rgb(colors.palette[usize::from(index.0)])),
                            StyleColor::Rgb(color) => Some(rgb(color)),
                        };
                        fg = lookup(style.fg_color).unwrap_or(foreground);
                        out.underline_color = lookup(style.underline_color);
                        out.attrs = Attrs {
                            bold: style.bold,
                            italic: style.italic,
                            faint: style.faint,
                            underline: underline(style.underline),
                            strikethrough: style.strikethrough,
                        };
                        if style.inverse {
                            let swapped = bg.unwrap_or(background);
                            bg = Some(fg);
                            fg = swapped;
                        }
                        if style.invisible {
                            out.text.clear();
                        }
                    }
                    let x16 = x as u16;
                    // 宽字符的右半格跟着左半格：匹配的终点只落在宽字符的头格上。
                    let tail = wide == CellWide::SpacerTail;
                    let highlight =
                        highlights.iter().find(|h| h.x0 <= x16 && (x16 <= h.x1 || (tail && x16 == h.x1 + 1)));
                    if let Some(highlight) = highlight {
                        let cell_bg = bg.unwrap_or(background);
                        let (hl_bg, hl_fg) = self.search_colors[usize::from(highlight.selected)];
                        bg = Some(resolve(hl_bg, fg, cell_bg));
                        fg = resolve(hl_fg, fg, cell_bg);
                    }
                    // 选中的单元格用配置的选区颜色。没配底色时用统一的蓝色、文字不变：
                    // 逐格反色会让彩色文字变成一块块彩色底，看起来像高亮而不像选区。
                    out.selected = selection.is_some_and(|s| s.start_x <= x16 && x16 <= s.end_x);
                    if out.selected {
                        let cell_bg = bg.unwrap_or(background);
                        let text = fg;
                        bg = Some(match self.selection_bg {
                            Some(c) => resolve(c, text, cell_bg),
                            None => default_selection_bg(background),
                        });
                        fg = match (self.selection_fg, self.selection_bg) {
                            (Some(c), _) => resolve(c, text, cell_bg),
                            (None, Some(_)) => cell_bg,
                            (None, None) => text,
                        };
                    }
                    out.fg = fg;
                    out.bg = bg;
                    x += 1;
                }
                row.set_dirty(false)?;
            }
        }

        frame.cursor = read_cursor(&snapshot, frame, cursor_colors)?;
        snapshot.set_dirty(Dirty::Clean)?;
        self.images.refresh(&snapshot, terminal, &mut frame.images)
    }
}

/// 读帧里的图片要的状态。
struct Images {
    it: ImageIterator<'static>,
    /// 上次读好的图片列表的版本（`Snapshot::image_placements_generation`）和当时单元格的像素宽高；
    /// 没读好过时为空。
    list: Option<(u64, u16, u16)>,
}

impl Images {
    /// 图片列表或单元格的像素尺寸变了时把 `out` 换成新的列表；读到一半出错时 `out` 不动，下次重读。
    /// 单元格尺寸变了、按像素定大小的放置占的格数却没变时列表的版本不变，换算成格数的大小要重算。
    fn refresh(
        &mut self,
        snapshot: &Snapshot<'static, '_>,
        terminal: &Terminal<'_>,
        out: &mut Vec<FrameImage>,
    ) -> Result<()> {
        let size = crate::vt::terminal_size(terminal)?;
        let key = (snapshot.image_placements_generation()?, size.cell_width_px, size.cell_height_px);
        if self.list == Some(key) {
            return Ok(());
        }
        let (cell_w, cell_h) = (f32::from(size.cell_width_px.max(1)), f32::from(size.cell_height_px.max(1)));
        let mut order = Vec::new();
        let mut placements = self.it.update(snapshot)?;
        while let Some(placement) = placements.next() {
            // 别的协议的图片和这个版本还不认识的层都跳过。
            if !matches!(placement.protocol(), Ok(ImageProtocol::Kitty)) {
                continue;
            }
            let layer = match placement.layer() {
                Ok(VtImageLayer::BelowBackground) => ImageLayer::BelowBackground,
                Ok(VtImageLayer::BelowText) => ImageLayer::BelowText,
                Ok(VtImageLayer::AboveText) => ImageLayer::AboveText,
                _ => continue,
            };
            let x = placement.viewport_col()? as f32 + placement.cell_offset_x()? as f32 / cell_w;
            let y = placement.viewport_row()? as f32 + placement.cell_offset_y()? as f32 / cell_h;
            order.push((
                layer,
                placement.z()?,
                FrameImage {
                    id: placement.image_id()?,
                    generation: placement.image_generation()?,
                    x,
                    y,
                    width: placement.pixel_width()? as f32 / cell_w,
                    height: placement.pixel_height()? as f32 / cell_h,
                    source: [
                        placement.source_x()?,
                        placement.source_y()?,
                        placement.source_width()?,
                        placement.source_height()?,
                    ],
                    layer,
                },
            ));
        }
        order.sort_by_key(|(layer, z, _)| (*layer, *z));
        *out = order.into_iter().map(|(.., image)| image).collect();
        self.list = Some(key);
        Ok(())
    }
}

/// 没配选区底色时的统一底色，按背景深浅取深色或浅色那种。
fn default_selection_bg(background: Rgb) -> Rgb {
    let Rgb(r, g, b) = background;
    let luma = 0.299 * f32::from(r) + 0.587 * f32::from(g) + 0.114 * f32::from(b);
    if luma < 128. { theme::SELECTION_ON_DARK } else { theme::SELECTION_ON_LIGHT }
}

/// 把配置的颜色按单元格的前景、背景色解析成具体值。
fn resolve(color: TerminalColor, fg: Rgb, bg: Rgb) -> Rgb {
    match color {
        TerminalColor::Rgb(color) => color,
        TerminalColor::CellForeground => fg,
        TerminalColor::CellBackground => bg,
    }
}

fn underline(style: style::Underline) -> Underline {
    match style {
        style::Underline::None => Underline::None,
        style::Underline::Double => Underline::Double,
        style::Underline::Curly => Underline::Curly,
        style::Underline::Dotted => Underline::Dotted,
        style::Underline::Dashed => Underline::Dashed,
        _ => Underline::Single,
    }
}

/// 视口里可见的光标；`frame` 的单元格和默认颜色须已是最新，用来判断光标是否落在
/// 宽字符上，以及解析跟随单元格的颜色。第三个参数是配置的光标色和光标下文字色，
/// 没配时分别用前景色和背景色。
fn read_cursor(
    snapshot: &Snapshot<'_, '_>,
    frame: &Frame,
    (color, text): (Option<TerminalColor>, Option<TerminalColor>),
) -> Result<Option<Cursor>> {
    if !snapshot.cursor_visible()? {
        return Ok(None);
    }
    let Some(vp) = snapshot.cursor_viewport()? else {
        return Ok(None);
    };
    let shape = match snapshot.cursor_visual_style()? {
        CursorStyle::Bar => CursorShape::Bar,
        CursorStyle::Underline => CursorShape::Underline,
        CursorStyle::BlockHollow => CursorShape::BlockHollow,
        _ => CursorShape::Block,
    };
    let index = usize::from(vp.y) * usize::from(frame.cols) + usize::from(vp.x);
    let cell = frame.cells.get(index);
    let cell_fg = cell.map_or(frame.foreground, |c| c.fg);
    let cell_bg = cell.and_then(|c| c.bg).unwrap_or(frame.background);
    Ok(Some(Cursor {
        x: vp.x,
        y: vp.y,
        shape,
        color: color.map_or(frame.foreground, |c| resolve(c, cell_fg, cell_bg)),
        text: text.map_or(frame.background, |c| resolve(c, cell_fg, cell_bg)),
        wide: cell.is_some_and(|c| c.wide),
        blinking: snapshot.cursor_blinking()?,
    }))
}
