//! 读 `uiautomator dump` 打印的元素树。它只有 `<node>` 一种元素，内容全在属性里，属性值里的特殊字符都转义过，
//! 按 `<`、`>`、`"` 切就行，用不着整个 XML 解析器。

use std::collections::HashMap;

use runode_types::simulator::SimulatorElement;

pub(super) fn parse(xml: &str) -> Vec<SimulatorElement> {
    let mut elements = Vec::new();
    let mut depth = 0;
    for tag in xml.split('<').skip(1).filter_map(|rest| Some(rest.split_once('>')?.0)) {
        if tag == "/node" {
            depth = u32::saturating_sub(depth, 1);
        } else if let Some(attributes) = tag.strip_prefix("node ") {
            elements.extend(element(attributes, depth));
            if !attributes.ends_with('/') {
                depth += 1;
            }
        }
    }
    elements
}

fn element(attributes: &str, depth: u32) -> Option<SimulatorElement> {
    // 切成「 名字=」和值交替的一列。
    let mut parts = attributes.split('"');
    let mut named = HashMap::new();
    while let (Some(name), Some(value)) = (parts.next(), parts.next()) {
        named.insert(name.trim().trim_end_matches('='), value);
    }
    let text = |name| named.get(name).map(|value| unescape(value)).unwrap_or_default();
    let on = |name| named.get(name) == Some(&"true");

    let kind = named.get("class")?.rsplit('.').next()?.to_owned();
    let [description, hint, shown] = ["content-desc", "hint", "text"].map(text);
    // 输入框里的字是它的值，别处的字就是名字。
    let (label, mut value) = if kind.ends_with("EditText") {
        (if description.is_empty() { hint } else { description }, shown)
    } else if description.is_empty() {
        (shown, String::new())
    } else if description == shown {
        (description, String::new())
    } else {
        (description, shown)
    };
    if value.is_empty() && on("checkable") {
        value = u8::from(on("checked")).to_string();
    }
    let bounds: Vec<i32> =
        named.get("bounds")?.split(['[', ',', ']']).filter_map(|number| number.parse().ok()).collect();
    let [left, top, right, bottom] = bounds[..] else { return None };
    Some(SimulatorElement {
        depth,
        kind,
        id: text("resource-id"),
        label,
        value,
        x: left,
        y: top,
        width: right.saturating_sub(left).try_into().unwrap_or(0),
        height: bottom.saturating_sub(top).try_into().unwrap_or(0),
        enabled: on("enabled"),
        focused: on("focused"),
    })
}

/// 换回转义过的字符：`&amp;` 这几个和 `&#10;`、`&#x1f600;` 这样写的编号。
fn unescape(text: &str) -> String {
    let mut parts = text.split('&');
    let mut plain = parts.next().unwrap_or_default().to_owned();
    for part in parts {
        let (name, rest) = part.split_once(';').unwrap_or((part, ""));
        let number = |digits: &str| match digits.strip_prefix('x') {
            Some(hex) => u32::from_str_radix(hex, 16).ok(),
            None => digits.parse().ok(),
        };
        plain.extend(match name {
            "amp" => Some('&'),
            "lt" => Some('<'),
            "gt" => Some('>'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ => name.strip_prefix('#').and_then(number).and_then(char::from_u32),
        });
        plain.push_str(rest);
    }
    plain
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tree_uiautomator_prints() {
        let xml = concat!(
            r#"<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation="0">"#,
            r#"<node index="0" text="" resource-id="" class="android.widget.FrameLayout" content-desc="" "#,
            r#"checkable="false" checked="false" enabled="true" focused="false" bounds="[0,0][1080,2400]" hint="">"#,
            r#"<node index="0" text="a &lt;b&gt; &amp; &quot;c&quot;&#10;d" resource-id="app:id/name" "#,
            r#"class="android.widget.EditText" content-desc="" checkable="false" checked="false" enabled="true" "#,
            r#"focused="true" bounds="[-12,63][933,252]" hint="Name" />"#,
            r#"<node index="1" text="" class="android.widget.LinearLayout" enabled="true" bounds="[0,300][1080,400]">"#,
            r#"<node index="0" text="Wi-Fi" class="android.widget.Switch" content-desc="" checkable="true" "#,
            r#"checked="true" enabled="false" bounds="[900,300][1080,400]" /></node>"#,
            r#"<node index="2" text="1" class="android.widget.Button" content-desc="Inbox" enabled="true" "#,
            r#"bounds="[0,500][90,600]" /></node></hierarchy>UI hierchary dumped to: /dev/tty"#,
        );
        let read: Vec<_> = parse(xml)
            .into_iter()
            .map(|found| (found.depth, found.kind, found.label, found.value, (found.x, found.y, found.width)))
            .collect();
        let expected = [
            (0, "FrameLayout", "", "", (0, 0, 1080)),
            (1, "EditText", "Name", "a <b> & \"c\"\nd", (-12, 63, 945)),
            (1, "LinearLayout", "", "", (0, 300, 1080)),
            (2, "Switch", "Wi-Fi", "1", (900, 300, 180)),
            (1, "Button", "Inbox", "1", (0, 500, 90)),
        ];
        assert_eq!(
            read,
            expected.map(|(depth, kind, label, value, place)| (depth, kind.into(), label.into(), value.into(), place))
        );
        let field = &parse(xml)[1];
        assert_eq!((field.id.as_str(), field.enabled, field.focused), ("app:id/name", true, true));
        assert!(!parse(xml)[3].enabled);
    }
}
