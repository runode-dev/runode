//! 加、删 NRPT 规则的 PowerShell 命令：系统照规则把 `DOMAIN` 下的域名交给 `ADDRESS` 解析。`.local` 的名字系统除了
//! mDNS 也照 NRPT 查 DNS。

use runode_types::engine::DOMAIN;

use crate::sites::ADDRESS;

/// 写在规则上的备注，只有我们加的才带着它。
pub fn comment() -> String {
    format!("Runode container domains ({DOMAIN})")
}

/// 规则管的名字：前面带点的是这个域名下的所有名字。
pub fn namespace() -> String {
    format!(".{DOMAIN}")
}

/// 删掉我们加过的，再加上一条。
pub fn add() -> String {
    format!(
        "{}; Add-DnsClientNrptRule -Namespace '{}' -NameServers '{ADDRESS}' -Comment '{}'; Clear-DnsClientCache",
        remove(),
        namespace(),
        comment()
    )
}

/// 只删我们加的。
pub fn remove() -> String {
    // 只用系统自带的模块：用户的模块目录里可能有同名的，在管理员权限下不能载入。
    format!(
        "$ErrorActionPreference = 'Stop'; $env:PSModulePath = $PSHOME + '\\Modules'; Get-DnsClientNrptRule | \
         Where-Object {{ $_.Comment -eq '{}' }} | ForEach-Object {{ Remove-DnsClientNrptRule -Name $_.Name -Force }}",
        comment()
    )
}

/// 让 PowerShell 跑 `script` 的参数，写成一行。
pub fn arguments(script: &str) -> String {
    format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"{script}\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rule_sends_the_domain_to_the_engine() {
        let comment = format!("Runode container domains ({DOMAIN})");
        let removes = format!(
            "Where-Object {{ $_.Comment -eq '{comment}' }} | \
             ForEach-Object {{ Remove-DnsClientNrptRule -Name $_.Name -Force }}"
        );
        assert!(remove().ends_with(&removes), "{}", remove());
        let adds = format!(
            "{removes}; Add-DnsClientNrptRule -Namespace '.{DOMAIN}' -NameServers '{ADDRESS}' -Comment '{comment}'; \
             Clear-DnsClientCache"
        );
        assert!(add().ends_with(&adds), "{}", add());
    }

    /// 填进去的值跳不出单引号，整段命令跳不出双引号。
    #[test]
    fn the_command_line_cannot_be_broken_out_of() {
        for value in [comment(), namespace(), ADDRESS.to_string()] {
            assert!(value.chars().all(|c| c.is_ascii_alphanumeric() || " .()-".contains(c)), "{value}");
        }
        for script in [add(), remove()] {
            assert!(!script.contains(['"', '\n']) && !script.ends_with('\\'), "{script}");
            assert_eq!(
                arguments(&script),
                format!("-NoProfile -NonInteractive -ExecutionPolicy Bypass -Command \"{script}\"")
            );
        }
    }
}
