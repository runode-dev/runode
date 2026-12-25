//! 读 `uitest dumpLayout` 写的元素树。

use std::{io, thread};

use runode_types::simulator::SimulatorElement;
use serde::Deserialize;

/// 界面嵌套得很深时，默认大小的栈读到一半就溢出，整个进程跟着退出。
const STACK: usize = 64 << 20;

#[derive(Deserialize)]
struct Node {
    attributes: Attributes,
    #[serde(default)]
    children: Vec<Self>,
}

/// 值都是文字，真假也是。
#[derive(Default, Deserialize)]
#[serde(default)]
struct Attributes {
    r#type: String,
    id: String,
    text: String,
    description: String,
    hint: String,
    /// `[左,上][右,下]`。
    bounds: String,
    checkable: String,
    checked: String,
    enabled: String,
    focused: String,
    visible: String,
}

pub(super) fn parse(json: &str) -> io::Result<Vec<SimulatorElement>> {
    let read = || {
        let mut reader = serde_json::Deserializer::from_str(json);
        // 界面嵌套的层数比 serde_json 默认许可的多。
        reader.disable_recursion_limit();
        // 最外面那个节点不是界面元素，它的子节点是各个窗口。
        let root = Node::deserialize(&mut reader)?;
        let mut elements = Vec::new();
        for window in root.children {
            add(window, 0, &mut elements);
        }
        Ok(elements)
    };
    thread::scope(|scope| {
        let reading = thread::Builder::new().stack_size(STACK).spawn_scoped(scope, read)?;
        reading.join().unwrap_or_else(|_| Err(io::Error::other("cannot read the tree")))
    })
}

fn add(Node { attributes, children }: Node, depth: u32, elements: &mut Vec<SimulatorElement>) {
    if attributes.visible == "false" {
        return;
    }
    elements.extend(element(attributes, depth));
    for child in children {
        add(child, depth + 1, elements);
    }
}

fn element(attributes: Attributes, depth: u32) -> Option<SimulatorElement> {
    let Attributes { r#type: kind, id, text, description, hint, .. } = attributes;
    // 输入框里的字是它的值，别处的字就是名字。
    let (label, mut value) = if ["TextInput", "TextArea", "SearchField", "RichEditor"].contains(&kind.as_str()) {
        (if description.is_empty() { hint } else { description }, text)
    } else if description.is_empty() || description == text {
        (text, String::new())
    } else {
        (description, text)
    };
    if value.is_empty() && attributes.checkable == "true" {
        value = u8::from(attributes.checked == "true").to_string();
    }
    let bounds: Vec<i32> = attributes.bounds.split(['[', ',', ']']).filter_map(|number| number.parse().ok()).collect();
    let [left, top, right, bottom] = bounds[..] else { return None };
    Some(SimulatorElement {
        depth,
        kind,
        id,
        label,
        value,
        x: left,
        y: top,
        width: right.saturating_sub(left).try_into().unwrap_or(0),
        height: bottom.saturating_sub(top).try_into().unwrap_or(0),
        enabled: attributes.enabled == "true",
        focused: attributes.focused == "true",
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_tree_uitest_writes() {
        let json = r#"{"attributes": {"type": "", "bounds": "[0,0][1280,2832]", "enabled": ""}, "children": [
            {"attributes": {"type": "root", "bounds": "[0,137][1280,2832]", "enabled": "true"}, "children": [
                {"attributes": {"type": "TextInput", "id": "name", "text": "Hi", "hint": "Name", "enabled": "true",
                    "focused": "true", "bounds": "[-4,304][1280,472]"}, "children": []},
                {"attributes": {"type": "Column", "visible": "false", "bounds": "[0,0][9,9]"}, "children": [
                    {"attributes": {"type": "Text", "text": "hidden", "bounds": "[0,0][9,9]"}, "children": []}]},
                {"attributes": {"type": "Toggle", "description": "Wi-Fi", "checkable": "true", "checked": "true",
                    "enabled": "false", "bounds": "[900,500][1080,600]"}, "children": []}]},
            {"attributes": {"type": "Text", "text": "04", "description": "", "bounds": "[77,49][139,111]"},
                "children": []}]}"#;
        let read = parse(json).unwrap();
        let shown: Vec<_> = read
            .iter()
            .map(|it| (it.depth, it.kind.as_str(), it.label.as_str(), it.value.as_str(), (it.x, it.y, it.width)))
            .collect();
        assert_eq!(
            shown,
            [
                (0, "root", "", "", (0, 137, 1280)),
                (1, "TextInput", "Name", "Hi", (-4, 304, 1284)),
                (1, "Toggle", "Wi-Fi", "1", (900, 500, 180)),
                (0, "Text", "04", "", (77, 49, 62)),
            ]
        );
        assert_eq!((read[1].id.as_str(), read[1].enabled, read[1].focused), ("name", true, true));
        assert!(!read[2].enabled);
        assert!(parse("Failed to get the layout").is_err());
    }

    #[test]
    fn reads_deeply_nested_screens() {
        let depth = 2000;
        let open = r#"{"attributes": {"type": "Column", "bounds": "[0,0][1,1]"}, "children": ["#;
        let json = format!("{}{}", open.repeat(depth), "]}".repeat(depth));
        assert_eq!(parse(&json).unwrap().len(), depth - 1);
    }
}
