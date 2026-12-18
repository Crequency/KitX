//! 文本模板的占位符词法。
//!
//! 语法固定为双花括号：{{input.name}} / {{var.name}} / {{nodeId.port}}。
//! 不用 ${...} 是为了避免与 Rust 的 format! 花括号规则冲突，也便于在 JSON 里直接书写。

/// 抽出模板里的占位符表达式（原样返回，不 trim、不校验）。
pub(crate) fn template_placeholders(template: &str) -> Vec<String> {
    let mut out = Vec::new();
    let chars: Vec<char> = template.chars().collect();
    let mut index = 0usize;
    while index < chars.len() {
        if chars[index] == '{' && index + 1 < chars.len() && chars[index + 1] == '{' {
            let mut cursor = index + 2;
            let mut expression = String::new();
            let mut closed = false;
            while cursor + 1 < chars.len() {
                if chars[cursor] == '}' && chars[cursor + 1] == '}' {
                    closed = true;
                    break;
                }
                expression.push(chars[cursor]);
                cursor += 1;
            }
            if closed {
                out.push(expression);
                index = cursor + 2;
                continue;
            }
            index += 2;
            continue;
        }
        index += 1;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_placeholders_in_order() {
        let found = template_placeholders("Hi {{input.name}} / {{info.os}} / {{bad");
        assert_eq!(found, vec!["input.name".to_string(), "info.os".to_string()]);
    }

    #[test]
    fn ignores_single_braces() {
        assert!(template_placeholders("a {b} c").is_empty());
    }
}
