//! 指针下能打开的东西：程序用 OSC 8 标出的超链接，或者屏幕文字里的网址和文件路径。界面在 ⌘ 点击时
//! 打开它，按着 ⌘ 悬停时给它画下划线。

use std::{
    ops::Range,
    path::{Path, PathBuf},
};

use libghostty_vt::{
    Terminal,
    error::{Error, Result},
    grid_ref::GridRef,
    point::{self, Point},
    screen::{CellWide, Row},
};
use runode_types::grid::GridPoint;

use super::{Session, log_err};

/// 能打开的东西。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// 网址，或者程序用 OSC 8 标出的 URI，交给系统按协议打开。
    Url(String),
    /// 存在的文件或目录。
    Path(PathBuf),
}

/// 指针下的链接，以及它在视口里占的单元格。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    pub target: LinkTarget,
    /// 每行一段，从上往下：软换行折开的链接占几行就有几段。
    pub spans: Vec<LinkSpan>,
}

/// 链接在视口第 `y` 行占的列。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkSpan {
    pub y: u16,
    pub x: Range<u16>,
}

/// 指针下可能的链接，按先后排好，第一个能打开的才是：网址直接算，路径要存在。读屏幕文字就能排出来，
/// 不碰文件系统；查路径在不在（`resolve`）可能卡很久，留给调用方放到别的线程上做。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkCandidates(Vec<Link>);

impl LinkCandidates {
    /// 要不要查文件系统：第一个候选是路径时要。不要时 `resolve` 当场就有结果。
    pub fn checks_paths(&self) -> bool {
        matches!(self.0[0].target, LinkTarget::Path(_))
    }

    /// 第一个能打开的候选。会对路径做 stat，路径在断开的网络卷或 autofs 下时可能阻塞几十秒，
    /// `checks_paths` 为真时别在界面线程上调。
    pub fn resolve(self) -> Option<Link> {
        self.resolve_with(|path| path.exists())
    }

    /// 第一个能打开的候选，路径在不在由 `exists` 判断：路径在别的机器上时用。
    pub fn resolve_with(self, exists: impl Fn(&Path) -> bool) -> Option<Link> {
        self.0.into_iter().find(|link| match &link.target {
            LinkTarget::Url(_) => true,
            LinkTarget::Path(path) => exists(path),
        })
    }

    /// 要查在不在的路径，按先后。
    pub fn paths(&self) -> Vec<PathBuf> {
        self.0
            .iter()
            .filter_map(|link| match &link.target {
                LinkTarget::Path(path) => Some(path.clone()),
                LinkTarget::Url(_) => None,
            })
            .collect()
    }
}

impl Link {
    /// 视口里 (`x`, `y`) 这一格在不在链接上。
    pub fn contains(&self, x: u16, y: u16) -> bool {
        self.spans.iter().any(|span| span.y == y && span.x.contains(&x))
    }
}

/// 逻辑行（软换行接起来的几行）里的一格。宽字符只记前一格，宽度为 2。
#[derive(Clone)]
struct LineCell {
    x: u16,
    y: u16,
    width: u16,
    /// 空白格是一个空格。
    text: String,
    uri: Option<String>,
}

impl Session {
    /// 视口里 `at` 这一格上可能的链接：程序用 OSC 8 标了超链接的就是它；没标的在这一行（连同软换行接着的
    /// 上下几行，以及 `join_hard_wraps` 认出的硬换行续行）的文字里找指针所在的网址或路径。路径只认存在的
    /// （由 `LinkCandidates::resolve` 查），相对路径按 shell 当前所在的目录解析，`~/` 开头的按 shell 所在
    /// 机器的家目录 `home`；不知道目录时只认绝对路径和 `~/` 开头的。一个候选也没有时为 `None`。
    pub fn links_at(&self, at: GridPoint, home: Option<&Path>) -> Option<LinkCandidates> {
        let size = self.size.get();
        if at.x < 0. || at.y < 0. || at.x >= f32::from(size.cols) || at.y >= f32::from(size.rows) {
            return None;
        }
        let (x, y) = (at.x as u16, at.y as u16);
        let line = log_err("read link line", logical_line(&self.terminal, y, size.rows))?;
        let index = line.iter().position(|cell| cell.y == y && (cell.x..cell.x + cell.width).contains(&x))?;
        if let Some(uri) = &line[index].uri {
            let same = |cell: &LineCell| cell.uri.as_ref() == Some(uri);
            let first = line[..index].iter().rposition(|cell| !same(cell)).map_or(0, |i| i + 1);
            let last = line[index..].iter().position(|cell| !same(cell)).map_or(line.len(), |i| index + i);
            let link = Link { target: LinkTarget::Url(uri.clone()), spans: spans(&line[first..last]) };
            return Some(LinkCandidates(vec![link]));
        }
        let cwd = self.cwd();
        let find_in = |cells: &[LineCell]| {
            let Some(index) = cells.iter().position(|cell| cell.y == y && (cell.x..cell.x + cell.width).contains(&x))
            else {
                return Vec::new();
            };
            let mut chars = Vec::new();
            let mut owners = Vec::new();
            for (i, cell) in cells.iter().enumerate() {
                for c in cell.text.chars() {
                    chars.push(c);
                    owners.push(i);
                }
            }
            let Some(pointer) = owners.iter().position(|&owner| owner == index) else {
                return Vec::new();
            };
            find(&chars, pointer, |text| path_of(text, cwd.as_deref(), home))
                .into_iter()
                .map(|(range, target)| Link {
                    target,
                    spans: spans(&cells[owners[range.start]..=owners[range.end - 1]]),
                })
                .collect()
        };
        // 接上硬换行的续行后，跨行的先试；不跨行的只在这一行里找：本来就到行尾为止的路径接上下一行的字就
        // 不存在了，轮到的会是它前面的一截，比如上级目录。
        let joined = log_err("read hard-wrapped lines", join_hard_wraps(&self.terminal, &line, size.rows)).flatten();
        let mut links: Vec<Link> = joined.as_deref().map(find_in).unwrap_or_default();
        let (top, bottom) = (line[0].y, line[line.len() - 1].y);
        links.retain(|link| link.spans.iter().any(|span| !(top..=bottom).contains(&span.y)));
        // 网址一定能打开，后面的轮不到。
        if !matches!(links.first(), Some(Link { target: LinkTarget::Url(_), .. })) {
            links.extend(find_in(&line));
        }
        (!links.is_empty()).then_some(LinkCandidates(links))
    }
}

/// Claude Code 这类程序自己按宽度折行：一行写满到最后一列，下一行先空几格缩进再接着写，中间是硬换行，
/// 终端不知道它们是一行。`line` 的头尾这样接着上下的逻辑行时，把它们接上并去掉续行开头的缩进；
/// 没有可接的时为 `None`。
fn join_hard_wraps(terminal: &Terminal<'_>, line: &[LineCell], rows: u16) -> Result<Option<Vec<LineCell>>> {
    let in_path = |cell: &LineCell| cell.text.chars().all(path_char);
    // 上下两行接得上时，上一行留下几格、下一行跳过几格缩进。
    let seam = |above: &[LineCell], below: &[LineCell]| {
        let indent = below.iter().take_while(|cell| cell.text == " ").count();
        // 没有缩进的下一行多半是另一段输出：写满最后一列的网址接上它就成了另一个网址，网址又不查在不在。
        let first = below.get(indent).filter(|cell| indent > 0 && in_path(cell))?;
        // 逻辑行的每一列都在 `above` 里，最后一格就在最后一列；只剩这一列、放不下宽字符时它空着。
        let blank = first.width == 2 && above.last()?.text == " ";
        let kept = above.len() - usize::from(blank);
        in_path(above[..kept].last()?).then_some((kept, indent))
    };
    let mut cells = line.to_vec();
    let mut joined = false;
    while cells[0].y > 0 {
        let mut above = logical_line(terminal, cells[0].y - 1, rows)?;
        let Some((kept, indent)) = seam(&above, &cells) else { break };
        above.truncate(kept);
        cells.splice(..indent, above);
        joined = true;
    }
    while let Some(next) = cells.last().map(|cell| cell.y + 1).filter(|&next| next < rows) {
        let below = logical_line(terminal, next, rows)?;
        let Some((kept, indent)) = seam(&cells, &below) else { break };
        cells.truncate(kept);
        cells.extend(below.into_iter().skip(indent));
        joined = true;
    }
    Ok(joined.then_some(cells))
}

/// 读出视口第 `y` 行所在的逻辑行：往上找到软换行的开头，往下接到不再软换行的那一行，只在视口里找。
fn logical_line(terminal: &Terminal<'_>, y: u16, rows: u16) -> Result<Vec<LineCell>> {
    let cols = terminal.cols()?;
    let grid_ref = |x: u16, y: u16| terminal.grid_ref(Point::Viewport(point::Coordinate { x, y: u32::from(y) }));
    let row = |y: u16| -> Result<Row> { grid_ref(0, y)?.row() };
    let mut top = y;
    while top > 0 && row(top)?.is_wrap_continuation()? {
        top -= 1;
    }
    let mut bottom = y;
    while bottom + 1 < rows && row(bottom)?.is_wrapped()? {
        bottom += 1;
    }
    let mut cells = Vec::new();
    for y in top..=bottom {
        let linked = row(y)?.has_hyperlink()?;
        for x in 0..cols {
            let grid_ref = grid_ref(x, y)?;
            let cell = grid_ref.cell()?;
            let width = match cell.wide()? {
                CellWide::SpacerTail | CellWide::SpacerHead => continue,
                CellWide::Wide => 2,
                CellWide::Narrow => 1,
            };
            let text = if cell.has_text()? { graphemes(&grid_ref)? } else { " ".to_owned() };
            let uri = if linked && cell.has_hyperlink()? { hyperlink_uri(&grid_ref)? } else { None };
            cells.push(LineCell { x, y, width, text, uri });
        }
    }
    Ok(cells)
}

fn graphemes(grid_ref: &GridRef<'_>) -> Result<String> {
    let mut buf = ['\0'; 16];
    match grid_ref.graphemes(&mut buf) {
        Ok(len) => Ok(buf[..len].iter().collect()),
        // 组合字符多得放不下时只取基本字符。
        Err(Error::OutOfSpace { .. }) => Ok(grid_ref.cell()?.codepoint()?.to_string()),
        Err(err) => Err(err),
    }
}

fn hyperlink_uri(grid_ref: &GridRef<'_>) -> Result<Option<String>> {
    let mut buf = vec![0; 2048];
    let len = match grid_ref.hyperlink_uri(&mut buf) {
        Err(Error::OutOfSpace { required }) if required > buf.len() => {
            buf.resize(required, 0);
            grid_ref.hyperlink_uri(&mut buf)?
        }
        result => result?,
    };
    Ok((len > 0).then(|| String::from_utf8_lossy(&buf[..len]).into_owned()))
}

/// 一行里每段相邻的格子合成一段。
fn spans(cells: &[LineCell]) -> Vec<LinkSpan> {
    let mut spans: Vec<LinkSpan> = Vec::new();
    for cell in cells {
        match spans.last_mut() {
            Some(span) if span.y == cell.y => span.x.end = cell.x + cell.width,
            _ => spans.push(LinkSpan { y: cell.y, x: cell.x..cell.x + cell.width }),
        }
    }
    spans
}

/// 在 `chars` 里找盖住第 `pointer` 个字的网址或路径，按先后返回各个候选在 `chars` 里的范围和打开的目标：
/// 网址只有一个；路径有几种读法（带不带 git 的前缀、从不从等号后面算、两头粘着的中文算不算），长的在前，
/// 存在的第一个才是。`path_of` 把像路径的文字换成完整路径，不查存在与否，换不了时为 `None`。
fn find(chars: &[char], pointer: usize, path_of: impl Fn(&str) -> Option<PathBuf>) -> Vec<(Range<usize>, LinkTarget)> {
    if let Some(url) = find_url(chars, pointer) {
        return vec![url];
    }
    if !path_char(chars[pointer]) {
        return Vec::new();
    }
    let start = chars[..pointer].iter().rposition(|&c| !path_char(c)).map_or(0, |i| i + 1);
    let end = chars[pointer..].iter().position(|&c| !path_char(c)).map_or(chars.len(), |i| pointer + i);
    // 中文和中文标点可能是文件名里的，也可能是紧挨着路径的正文，所以它们的两边都可能是路径的头尾，只有连着的
    // 文字中间不断开；`S=路径`、`--out=路径` 这样前面粘着变量名或选项的，也可能从等号后面开始。
    let prose = |c: char| !link_char(c) && c != '\\';
    let word = |c: char| prose(c) && (c.is_alphanumeric() || crate::cell_width(c) == 0);
    let splits = |i: usize| !(word(chars[i - 1]) && word(chars[i]));
    let mut starts: Vec<usize> = (start + 1..=pointer)
        .rev()
        .filter(|&i| chars[i - 1] == '=' || (prose(chars[i - 1]) && splits(i)))
        .take(MAX_SPLITS)
        .collect();
    starts.push(start);
    let mut ends: Vec<usize> = (pointer + 1..end).filter(|&i| prose(chars[i]) && splits(i)).take(MAX_SPLITS).collect();
    ends.push(end);
    let run = trim(chars, start..end).len();
    let mut found = Vec::new();
    for &start in starts.iter().rev() {
        for &end in ends.iter().rev() {
            let range = trim(chars, start..end);
            let reading = &chars[range.clone()];
            // 带着协议名的是网址，不当路径。
            if !range.contains(&pointer) || scheme_start(reading).is_some() {
                continue;
            }
            // 从一段中文里截出来的，没有分隔符和点就当是正文，不拿去查：路径在别的机器上时，查一次要走网络。
            if range.len() < run && reading.iter().any(|&c| prose(c)) && !reading.iter().any(|c| r"/\.".contains(*c)) {
                continue;
            }
            let text: String = reading.iter().collect();
            // git diff 的 `a/`、`b/` 前缀。
            let unprefixed = text.strip_prefix("a/").or_else(|| text.strip_prefix("b/"));
            for text in [Some(text.as_str()), unprefixed].into_iter().flatten() {
                if let Some(path) = path_of(strip_location(text)) {
                    found.push((range.clone(), LinkTarget::Path(path)));
                }
            }
        }
    }
    found
}

/// 路径的开头、结尾各最多试几处离指针最近的分界，候选的个数才不随行长增加。中文的目录每一级有一处，名字里的
/// 数字和括号另算。
/// shortcut: 头尾离指针超过这么多处分界的路径认不全，遇到真有这么长的再改成逐级目录查。
const MAX_SPLITS: usize = 24;

/// 在 `chars` 里找盖住第 `pointer` 个字的网址。网址里还能有括号和方括号（维基百科的
/// `Function_(mathematics)`、IPv6 的 `http://[::1]:3000/`），配对的一起算进来；没配对的右括号是网址的
/// 结尾，`(见 https://x/a)`、`[文字](https://x/a)` 外面那层括号不是网址的，紧挨着的
/// `[a](https://a)[b](https://b)` 也各是各的。最后去掉句末的标点。
fn find_url(chars: &[char], pointer: usize) -> Option<(Range<usize>, LinkTarget)> {
    let url_char = |c: char| link_char(c) || matches!(c, '(' | ')' | '[' | ']');
    if !url_char(chars[pointer]) {
        return None;
    }
    let start = chars[..pointer].iter().rposition(|&c| !url_char(c)).map_or(0, |i| i + 1);
    let end = chars[pointer..].iter().position(|&c| !url_char(c)).map_or(chars.len(), |i| pointer + i);
    // 一段里可能有几个网址，从前往后一个个看；网址里套着的网址（`?to=https://…`）算外面那一个。
    let mut from = start;
    loop {
        let url_start = from + scheme_start(&chars[from..end])?;
        if url_start > pointer {
            return None;
        }
        let (mut parens, mut brackets) = (0usize, 0usize);
        let mut url_end = end;
        for (ix, &c) in chars.iter().enumerate().take(end).skip(url_start) {
            let depth = match c {
                '(' | ')' => &mut parens,
                '[' | ']' => &mut brackets,
                _ => continue,
            };
            if matches!(c, '(' | '[') {
                *depth += 1;
            } else if *depth == 0 {
                url_end = ix;
                break;
            } else {
                *depth -= 1;
            }
        }
        let range = trim(chars, url_start..url_end);
        if range.contains(&pointer) {
            return Some((range.clone(), LinkTarget::Url(chars[range].iter().collect())));
        }
        from = url_end.max(url_start + 1);
    }
}

/// 网址和路径里都能出现的字。中日韩这类宽字符不算：网址不查在不在，分不出紧挨着它的中文是不是正文。
fn link_char(c: char) -> bool {
    match c {
        'a'..='z' | 'A'..='Z' | '0'..='9' => true,
        '-' | '_' | '.' | '~' | '/' | ':' | '@' | '%' | '+' | '=' | '#' | '?' | '&' | ',' | '!' | '$' | '*' | ';' => {
            true
        }
        _ => !c.is_ascii() && c.is_alphanumeric() && crate::cell_width(c) == 1,
    }
}

/// 能出现在路径里的字：`link_char` 之外还有 Windows 路径的分隔符 `\`，以及 ASCII 以外的字（中日韩文字和
/// 标点、组合字符），空白不算。
fn path_char(c: char) -> bool {
    link_char(c) || c == '\\' || (!c.is_ascii() && !c.is_whitespace())
}

/// 去掉句末的标点：结尾的 `.,:;!?`，开头的 `,:;!?`（开头的 `.` 是 `./`、`../` 的一部分）。
fn trim(chars: &[char], mut range: Range<usize>) -> Range<usize> {
    while range.end > range.start && matches!(chars[range.end - 1], '.' | ',' | ':' | ';' | '!' | '?') {
        range.end -= 1;
    }
    while range.start < range.end && matches!(chars[range.start], ',' | ':' | ';' | '!' | '?') {
        range.start += 1;
    }
    range
}

/// `chars` 里第一个 `协议名://` 开头的位置；协议名由字母开头，后面是字母、数字和 `+.-`。`file` 之外没有主机的
/// （`unix:///…`）不算。
fn scheme_start(chars: &[char]) -> Option<usize> {
    chars.windows(3).enumerate().filter(|(_, w)| *w == [':', '/', '/']).find_map(|(colon, _)| {
        let start = chars[..colon]
            .iter()
            .rposition(|&c| !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
            .map_or(0, |i| i + 1);
        let scheme = &chars[start..colon];
        let host = chars.get(colon + 3).is_some_and(|&c| c != '/' || scheme == ['f', 'i', 'l', 'e']);
        (scheme.first().is_some_and(char::is_ascii_alphabetic) && host).then_some(start)
    })
}

/// 去掉路径后面的位置：`:行`、`:行:列`、`#L行`。
fn strip_location(text: &str) -> &str {
    let text = match text.rfind("#L") {
        Some(i) if text[i + 2..].bytes().all(|b| b.is_ascii_digit() || b == b'-' || b == b'L') => &text[..i],
        _ => text,
    };
    let mut text = text;
    for _ in 0..2 {
        match text.rsplit_once(':') {
            Some((head, tail)) if !head.is_empty() && !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => {
                text = head;
            }
            _ => break,
        }
    }
    text
}

/// 像路径的文字换成完整路径：`~/` 开头的按家目录 `home`，相对路径按 `cwd`。不查存在与否。Windows 的
/// 绝对路径（`C:\`、`C:/` 开头的和 UNC 的 `\\服务器\共享`）不管本机是什么系统都原样用：shell 可能在
/// 别的机器上。单独的 `~` 和斜杠不算：多半是正文和代码里的（「和/或」、`//` 开头的注释），又总是存在。
fn path_of(text: &str, cwd: Option<&Path>, home: Option<&Path>) -> Option<PathBuf> {
    if text == "~" || text.chars().all(|c| c == '/') {
        return None;
    }
    let drive = |text: &str| {
        let bytes = text.as_bytes();
        bytes.len() > 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/')
    };
    Some(match text.strip_prefix("~/") {
        Some(rest) => home?.join(rest),
        None if text.starts_with('/') || text.starts_with(r"\\") || drive(text) => PathBuf::from(text),
        None => cwd?.join(text),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 在 `line` 里找盖住 `needle` 第一个字的链接，取第一个能打开的候选（和 `LinkCandidates::resolve`
    /// 一样）；`exists` 里的相对路径算存在，都解析成 `/cwd/` 下。
    fn found(line: &str, needle: &str, exists: &[&str]) -> Option<(String, LinkTarget)> {
        let chars: Vec<char> = line.chars().collect();
        let byte = line.find(needle).unwrap();
        let pointer = line[..byte].chars().count();
        let cwd = |text: &str| Path::new("/cwd").join(text);
        let (range, target) =
            find(&chars, pointer, |text| Some(cwd(text))).into_iter().find(|(_, target)| match target {
                LinkTarget::Url(_) => true,
                LinkTarget::Path(path) => exists.iter().any(|text| cwd(text) == *path),
            })?;
        Some((chars[range].iter().collect(), target))
    }

    fn url(s: &str) -> LinkTarget {
        LinkTarget::Url(s.to_owned())
    }

    fn path(s: &str) -> LinkTarget {
        LinkTarget::Path(Path::new("/cwd").join(s))
    }

    #[test]
    fn finds_a_url_without_the_trailing_punctuation() {
        let line = "see https://example.com/a?b=1&c=2. Then";
        assert_eq!(
            found(line, "example", &[]),
            Some(("https://example.com/a?b=1&c=2".into(), url("https://example.com/a?b=1&c=2")))
        );
        assert_eq!(found(line, "see", &[]), None);
    }

    #[test]
    fn a_url_starts_at_its_scheme() {
        let line = "url=http://localhost:3000/";
        assert_eq!(found(line, "local", &[]), Some(("http://localhost:3000/".into(), url("http://localhost:3000/"))));
        assert_eq!(found(line, "url", &[]), None);
    }

    /// 网址里配对的括号和方括号是网址的一部分，包在网址外面的不是。
    #[test]
    fn a_url_keeps_its_own_brackets() {
        let wiki = "https://en.wikipedia.org/wiki/Function_(mathematics)";
        assert_eq!(found(&format!("see {wiki}."), "wiki", &[]), Some((wiki.into(), url(wiki))));
        assert_eq!(found(&format!("see {wiki}"), "math", &[]), Some((wiki.into(), url(wiki))));
        let local = "http://[::1]:3000/";
        assert_eq!(found(&format!("at {local} now"), "::1", &[]), Some((local.into(), url(local))));
        assert_eq!(
            found("(see https://x.com/a)", "x.com", &[]),
            Some(("https://x.com/a".into(), url("https://x.com/a")))
        );
        assert_eq!(
            found("[doc](https://x.com/a).", "x.com", &[]),
            Some(("https://x.com/a".into(), url("https://x.com/a")))
        );
        assert_eq!(found("[doc](https://x.com/a)", "doc", &[]), None);
        assert_eq!(
            found("[unix:///run/x.sock](https://x.com/a)", "x.com", &[]),
            Some(("https://x.com/a".into(), url("https://x.com/a")))
        );
    }

    /// 紧挨着的两个 Markdown 链接各是各的：没配对的右括号是网址的结尾，不只在末尾才去掉。
    #[test]
    fn adjacent_markdown_links_stay_apart() {
        let line = "[a](https://a.example)[b](https://b.example)";
        assert_eq!(found(line, "a.example", &[]), Some(("https://a.example".into(), url("https://a.example"))));
        assert_eq!(found(line, "b.example", &[]), Some(("https://b.example".into(), url("https://b.example"))));
        let wiki = "https://x/Function_(mathematics)";
        assert_eq!(found(&format!("[w]({wiki})[n](https://y/)"), "Function", &[]), Some((wiki.into(), url(wiki))));
        // 网址里的网址（跳转参数）仍算外面那一个。
        let outer = "https://x/go?to=https://y/";
        assert_eq!(found(outer, "y/", &[]), Some((outer.into(), url(outer))));
    }

    /// 网址后面跟着很多没配对的右括号：只扫一遍，不随括号数平方地变慢。
    #[test]
    fn many_unmatched_closing_brackets_are_linear() {
        let line = format!("https://x/{}", ")".repeat(200_000));
        let started = std::time::Instant::now();
        assert_eq!(found(&line, "x/", &[]), Some(("https://x/".into(), url("https://x/"))));
        assert!(started.elapsed() < std::time::Duration::from_secs(2), "{:?}", started.elapsed());
    }

    #[test]
    fn finds_an_existing_path_with_a_line_number() {
        let line = "  ⎿  Updated src/main.rs:12:5, done";
        assert_eq!(found(line, "main", &["src/main.rs"]), Some(("src/main.rs:12:5".into(), path("src/main.rs"))));
        assert_eq!(found(line, "main", &[]), None);
        assert_eq!(found(line, "Updated", &["src/main.rs"]), None);
    }

    #[test]
    fn brackets_quotes_and_prose_end_a_path() {
        assert_eq!(
            found("⏺ Update(src/lib.rs)", "lib", &["src/lib.rs"]),
            Some(("src/lib.rs".into(), path("src/lib.rs")))
        );
        assert_eq!(found("改了`a.rs`和b.rs文件", "b.rs", &["b.rs"]), Some(("b.rs".into(), path("b.rs"))));
        assert_eq!(found("\"./x/y\"", "x", &["./x/y"]), Some(("./x/y".into(), path("./x/y"))));
    }

    /// 路径里可以有中文；紧挨着路径的中文是正文还是文件名，看哪种读法的文件存在，都存在时取长的。
    #[test]
    fn a_path_keeps_its_wide_characters() {
        let dir = "~/Downloads/app-2.3.0-对比/";
        for line in [format!("图在 {dir}："), format!("图在{dir}里面")] {
            for needle in ["Down", "对", "比", "/：", "/里"] {
                if line.contains(needle) {
                    assert_eq!(found(&line, needle, &[dir]), Some((dir.into(), path(dir))), "{line} {needle}");
                }
            }
            assert_eq!(found(&line, "图", &[dir]), None);
        }
        let line = "看docs/设计/说明.md:12处";
        let file = "docs/设计/说明.md";
        assert_eq!(found(line, "说明", &[file, "docs/"]), Some((format!("{file}:12"), path(file))));
        assert_eq!(found("--out=对比/a.rs", "比", &["对比/a.rs"]), Some(("对比/a.rs".into(), path("对比/a.rs"))));
        assert_eq!(found("和b.rs", "b.rs", &["和b.rs", "b.rs"]), Some(("和b.rs".into(), path("和b.rs"))));
    }

    /// 每一级目录都是中文的路径，点在哪一段都是整条，不落到中间的某一级目录。
    #[test]
    fn a_deep_path_is_found_from_every_part() {
        let file = "~/文档/项目/设计/资料/归档/说明/a.md";
        let exists = ["~/文档/", "~/文档/项目/设计/", "~/文档/项目/设计/资料/归档/说明/", file];
        for line in [format!("存到 {file}里"), format!("图在{file}，")] {
            for needle in ["~", "文档", "设计", "说明", "a.md"] {
                assert_eq!(found(&line, needle, &exists), Some((file.into(), path(file))), "{line} {needle}");
            }
        }
        let file = "~/工作/2024年度/12月26日（周四）/第3次会议（终稿）/纪要v2（定稿）.md";
        let exists = [
            "~/工作/",
            "~/工作/2024年度/12月26日（周四）/",
            "~/工作/2024年度/12月26日（周四）/第3次会议（终稿）/",
            file,
        ];
        for line in [format!("存到 {file}，"), format!("在{file}里")] {
            for needle in ["~", "工作", "周四", "纪要"] {
                assert_eq!(found(&line, needle, &exists), Some((file.into(), path(file))), "{line} {needle}");
            }
        }
        let file = "/data/year=2024/month=12/day=26/hour=03/part.parquet";
        assert_eq!(found(&format!("--out={file}"), "part", &[file]), Some((file.into(), path(file))));
    }

    /// 中文标点、分解写法的浊音符也能在文件名里；路径后面的标点不算。
    #[test]
    fn a_path_keeps_chinese_punctuation_and_combining_marks() {
        for file in ["~/报告（终稿）/《说明》、a.md", "~/報告/シ\u{3099}ェ/a.md", "~/报告（终稿）"]
        {
            for line in [format!("在{file}，还有别的。"), format!("（{file}）。")] {
                for needle in ["~", "告"] {
                    assert_eq!(found(&line, needle, &["~/", file]), Some((file.into(), path(file))), "{line} {needle}");
                }
            }
        }
        assert_eq!(found("改了a.rs，b.rs。", "b.rs", &["b.rs"]), Some(("b.rs".into(), path("b.rs"))));
        let file = "~/文档/关于“十四五”规划——草稿….md";
        for needle in ["文档", "十四五", ".md"] {
            assert_eq!(found(&format!("在“{file}”里"), needle, &["~/文档/", file]), Some((file.into(), path(file))));
        }
    }

    /// 普通的中文正文不拿去查。
    #[test]
    fn prose_has_few_readings() {
        let chars: Vec<char> = "两边连的，是同一份、预发数据（共5张、15组）。".chars().collect();
        for pointer in 0..chars.len() {
            assert!(find(&chars, pointer, |text| Some(PathBuf::from(text))).len() <= 2, "{pointer}");
        }
    }

    /// 网址不查在不在，紧挨着它的中文不算进去，点在中文上也不打开它。
    #[test]
    fn a_url_ends_at_a_wide_character() {
        let line = "见https://x.com/a和src/b.rs";
        assert_eq!(found(line, "x.com", &[]), Some(("https://x.com/a".into(), url("https://x.com/a"))));
        assert_eq!(found(line, "见", &[]), None);
        assert_eq!(found(line, "和", &[]), None);
        assert_eq!(found(line, "src", &["src/b.rs"]), Some(("src/b.rs".into(), path("src/b.rs"))));
    }

    /// 中文和英文反复相接时，候选的个数有上限，不随一行的长度增长。
    #[test]
    fn mixed_text_has_few_readings() {
        let chars: Vec<char> = "a中".repeat(5_000).chars().collect();
        let readings = find(&chars, 5_000, |text| Some(PathBuf::from(text)));
        assert!(readings.len() <= (MAX_SPLITS + 1).pow(2), "{}", readings.len());
    }

    #[test]
    fn a_path_starts_after_an_assignment() {
        let line = "$ S=/tmp/x/scratchpad; cat";
        assert_eq!(
            found(line, "x/", &["/tmp/x/scratchpad"]),
            Some(("/tmp/x/scratchpad".into(), path("/tmp/x/scratchpad")))
        );
        assert_eq!(found(line, "S=", &["/tmp/x/scratchpad"]), None);
        assert_eq!(found("--out=a.rs", "a.rs", &["a.rs"]), Some(("a.rs".into(), path("a.rs"))));
    }

    #[test]
    fn drops_the_git_diff_prefix() {
        assert_eq!(
            found("+++ b/crates/x.rs", "crates", &["crates/x.rs"]),
            Some(("b/crates/x.rs".into(), path("crates/x.rs")))
        );
    }

    /// Windows 的路径整个算一个，不在反斜杠处切成几截、各按当前目录去找同名的文件。
    #[test]
    fn finds_a_windows_path() {
        let line = r"error at C:\repo\src\main.rs:12:5, \\server\share\a.txt";
        let windows = r"C:\repo\src\main.rs";
        assert_eq!(found(line, "main", &[windows]), Some((format!("{windows}:12:5"), path(windows))));
        assert_eq!(found(line, "main", &["main.rs", r"src\main.rs"]), None);
        let unc = r"\\server\share\a.txt";
        assert_eq!(found(line, "share", &[unc]), Some((unc.into(), path(unc))));
        // 反斜杠后面的那截不当网址。
        assert_eq!(found(r"https://x\y", "y", &[]), None);
        assert_eq!(found(r"see https://x/a\n", "x/a", &[]), Some(("https://x/a".into(), url("https://x/a"))));
    }

    #[test]
    fn windows_absolute_paths_ignore_the_directory() {
        let cwd = Some(Path::new("/cwd"));
        for text in [r"C:\repo\a.rs", "c:/repo/a.rs", r"\\server\share\a.rs"] {
            assert_eq!(path_of(text, cwd, None), Some(PathBuf::from(text)), "{text}");
        }
        assert_eq!(path_of(r"src\a.rs", cwd, None), Some(Path::new("/cwd").join(r"src\a.rs")));
        assert_eq!(path_of("C:", cwd, None), Some(Path::new("/cwd").join("C:")));
    }

    #[test]
    fn slashes_alone_are_not_a_path() {
        for text in ["", "/", "//", "///"] {
            assert_eq!(path_of(text, Some(Path::new("/cwd")), None), None, "{text}");
        }
    }

    #[test]
    fn strips_locations() {
        assert_eq!(strip_location("a.rs:12:5"), "a.rs");
        assert_eq!(strip_location("a.rs:12"), "a.rs");
        assert_eq!(strip_location("a.rs#L3-L9"), "a.rs");
        assert_eq!(strip_location("a:b"), "a:b");
        assert_eq!(strip_location("12"), "12");
    }
}
