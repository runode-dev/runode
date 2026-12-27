//! DNS 的应答（RFC 1035）：只答 `DOMAIN` 下的域名，都是 `ADDRESS`。

use runode_types::engine::DOMAIN;

use super::{ADDRESS, TTL};

const HEADER: usize = 12;

/// 记录的类型和类别。
const A: u16 = 1;
const SOA: u16 = 6;
const IN: u16 = 1;

/// 应答里的结果。
const NO_ERROR: u8 = 0;
const FORMAT_ERROR: u8 = 1;
const NO_SUCH_NAME: u8 = 3;
const NOT_IMPLEMENTED: u8 = 4;
const REFUSED: u8 = 5;

/// 答 `query`，`domains` 是现在有的域名（整个域名，小写）。连头都不全的，和本身就是应答的，不答。
pub fn answer(query: &[u8], domains: &[String]) -> Option<Vec<u8>> {
    let header = query.first_chunk::<HEADER>()?;
    if header[2] & 0x80 != 0 {
        return None;
    }
    if header[2] & 0x78 != 0 {
        return Some(reply(header, NOT_IMPLEMENTED, &[]));
    }
    let Some(question) = Question::read(query).filter(|_| header[4..6] == [0, 1]) else {
        return Some(reply(header, FORMAT_ERROR, &[]));
    };
    let Question { name, kind, class, bytes } = question;
    if class != IN || !is_under(&name, DOMAIN) {
        return Some(reply(header, REFUSED, bytes));
    }
    let known = domains.contains(&name);
    // 下面还有域名的，自己没有记录也算在。
    let exists = known || domains.iter().any(|domain| is_under(domain, &name));
    let mut out = reply(header, if exists { NO_ERROR } else { NO_SUCH_NAME }, bytes);
    // 是 `DOMAIN` 说了算的应答。
    out[2] |= 0x04;
    if known && kind == A {
        out[7] = 1;
        record(&mut out, HEADER, A, &ADDRESS.octets());
    } else {
        // 带上 SOA，系统才不会把「没有」记得比 `TTL` 久（RFC 2308）。
        out[9] = 1;
        let mut data = vec![0, 0];
        for number in [1, 3600, 600, 86400, TTL] {
            data.extend(number.to_be_bytes());
        }
        // `DOMAIN` 在问的名字的末尾：每段前面一个长度，最后一个零。
        let domain = HEADER + bytes.len() - 4 - (DOMAIN.len() + 2);
        record(&mut out, domain, SOA, &data);
    }
    Some(out)
}

/// `name` 就是 `domain`，或者在它下面。
fn is_under(name: &str, domain: &str) -> bool {
    name.strip_suffix(domain).is_some_and(|front| front.is_empty() || front.ends_with('.'))
}

/// 应答的头，后面抄上问题 `question`。
fn reply(query: &[u8; HEADER], code: u8, question: &[u8]) -> Vec<u8> {
    let mut out = vec![0; HEADER];
    out[..2].copy_from_slice(&query[..2]);
    // 操作码和要不要递归照抄。
    out[2] = 0x80 | query[2] & 0x79;
    out[3] = code;
    out[5] = u8::from(!question.is_empty());
    out.extend(question);
    out
}

/// 接上一条记录，它的名字在包里 `name` 那个位置写过。
fn record(out: &mut Vec<u8>, name: usize, kind: u16, data: &[u8]) {
    for part in [0xc000 | name as u16, kind, IN] {
        out.extend(part.to_be_bytes());
    }
    out.extend(TTL.to_be_bytes());
    out.extend((data.len() as u16).to_be_bytes());
    out.extend(data);
}

struct Question<'a> {
    /// 小写，末尾没有点。
    name: String,
    kind: u16,
    class: u16,
    /// 它在包里的样子。
    bytes: &'a [u8],
}

impl<'a> Question<'a> {
    /// 读包里的头一个问题，不合规矩的不要。
    fn read(query: &'a [u8]) -> Option<Self> {
        let (mut at, mut name) = (HEADER, String::new());
        loop {
            let len = usize::from(*query.get(at)?);
            at += 1;
            if len == 0 {
                break;
            }
            let label = query.get(at..at + len)?;
            at += len;
            // 最长 63，再大的是压缩用的指针，问题里不该有；一段里头带点的和分成两段的写出来一样。
            if len > 63 || at - HEADER > 254 || label.contains(&b'.') {
                return None;
            }
            if !name.is_empty() {
                name.push('.');
            }
            name.push_str(&String::from_utf8_lossy(label).to_ascii_lowercase());
        }
        let &[kind_high, kind_low, class_high, class_low] = query.get(at..at + 4)? else { return None };
        Some(Self {
            name,
            kind: u16::from_be_bytes([kind_high, kind_low]),
            class: u16::from_be_bytes([class_high, class_low]),
            bytes: &query[HEADER..at + 4],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AAAA: u16 = 28;

    fn query(name: &str, kind: u16) -> Vec<u8> {
        // 编号 0x1234，要递归，一个问题。
        let mut out = vec![0x12, 0x34, 0x01, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        for label in name.split('.') {
            out.push(label.len() as u8);
            out.extend(label.as_bytes());
        }
        out.push(0);
        out.extend(kind.to_be_bytes());
        out.extend(IN.to_be_bytes());
        out
    }

    fn ask(query: &[u8]) -> Option<Vec<u8>> {
        answer(query, &[format!("web.{DOMAIN}"), format!("db.shop.{DOMAIN}")])
    }

    /// 结果，和回答、权威两栏各有几条。
    fn outcome(answer: &[u8]) -> (u8, u8, u8) {
        assert_eq!(answer[..2], [0x12, 0x34]);
        assert_eq!(answer[2] & 0x81, 0x81, "a reply that repeats the recursion flag");
        (answer[3], answer[7], answer[9])
    }

    #[test]
    fn known_names_have_the_address() {
        for name in [format!("web.{DOMAIN}"), format!("DB.Shop.{}", DOMAIN.to_uppercase())] {
            let query = query(&name, A);
            let answer = ask(&query).unwrap();
            assert_eq!(outcome(&answer), (NO_ERROR, 1, 0), "{name}");
            // 问题原样抄回，大小写也不变。
            assert_eq!(answer[HEADER..query.len()], query[HEADER..]);
            let [a, b, c, d] = ADDRESS.octets();
            assert_eq!(answer[query.len()..], [0xc0, 12, 0, 1, 0, 1, 0, 0, 0, TTL as u8, 0, 4, a, b, c, d]);
        }
    }

    #[test]
    fn other_types_and_parents_are_empty() {
        for (name, kind) in [("web.", AAAA), ("web.", 65), ("web.", 255), ("shop.", A), ("", A)] {
            let answer = ask(&query(&format!("{name}{DOMAIN}"), kind)).unwrap();
            assert_eq!(outcome(&answer), (NO_ERROR, 0, 1), "{name} {kind}");
        }
    }

    /// 没有的名字带着 SOA，它的名字指回问题里的 `DOMAIN`。
    #[test]
    fn unknown_names_do_not_exist() {
        for name in ["api.", "web.web.", "xshop.", "é."] {
            let query = query(&format!("{name}{DOMAIN}"), A);
            let answer = ask(&query).unwrap();
            assert_eq!(outcome(&answer), (NO_SUCH_NAME, 0, 1), "{name}");
            let soa = &answer[query.len()..];
            let at = usize::from(u16::from_be_bytes([soa[0], soa[1]]) & 0x3fff);
            let first = DOMAIN.split('.').next().unwrap();
            assert_eq!(answer[at..][..=first.len()], [&[first.len() as u8], first.as_bytes()].concat());
            assert_eq!(soa.len(), 12 + 22);
            assert_eq!(soa[soa.len() - 4..], TTL.to_be_bytes());
        }
    }

    #[test]
    fn other_domains_and_classes_are_refused() {
        for name in ["example.com".to_owned(), "local".to_owned(), format!("web{DOMAIN}"), format!("{DOMAIN}.com")] {
            assert_eq!(outcome(&ask(&query(&name, A)).unwrap()), (REFUSED, 0, 0), "{name}");
        }
        let mut chaos = query(&format!("web.{DOMAIN}"), A);
        *chaos.last_mut().unwrap() = 3;
        assert_eq!(outcome(&ask(&chaos).unwrap()), (REFUSED, 0, 0));
    }

    #[test]
    fn malformed_queries_are_rejected() {
        let whole = query(&format!("web.{DOMAIN}"), A);
        for len in 0..whole.len() {
            let answer = ask(&whole[..len]);
            assert_eq!(answer.as_deref().map(outcome), (len >= HEADER).then_some((FORMAT_ERROR, 0, 0)), "{len}");
        }
        let with = |change: &dyn Fn(&mut Vec<u8>)| {
            let mut query = whole.clone();
            change(&mut query);
            ask(&query)
        };
        // 本身是应答的不答，免得和别的服务器来回答个没完。
        assert_eq!(with(&|query| query[2] |= 0x80), None);
        assert_eq!(outcome(&with(&|query| query[2] |= 0x28).unwrap()), (NOT_IMPLEMENTED, 0, 0));
        for bad in [
            // 没有问题，或者有两个。
            with(&|query| query[5] = 0),
            with(&|query| query[5] = 2),
            // 名字是指着自己的指针；一段里头带点。
            with(&|query| query[12..14].copy_from_slice(&[0xc0, 12])),
            with(&|query| query[14] = b'.'),
            // 名字太长。
            ask(&query(&["a"; 130].join("."), A)),
        ] {
            assert_eq!(outcome(&bad.unwrap()), (FORMAT_ERROR, 0, 0));
        }
    }

    /// 后面多带的（EDNS 的选项）不理会。
    #[test]
    fn additional_records_are_ignored() {
        let mut query = query(&format!("web.{DOMAIN}"), A);
        query[11] = 1;
        query.extend([0, 0, 41, 0x10, 0, 0, 0, 0, 0, 0, 0]);
        let answer = ask(&query).unwrap();
        assert_eq!((outcome(&answer), answer[11]), ((NO_ERROR, 1, 0), 0));
    }
}
