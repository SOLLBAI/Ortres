#![allow(dead_code)]
//! The keybinding `when` expression parser, ported from `tokenizeWhenExpression` and
//! `parseKeybindingWhenExpression` in `packages/shared/src/keybindings.ts`.

use serde_json::{Value, json};

/// `MAX_WHEN_EXPRESSION_DEPTH` in packages/contracts/src/keybindings.ts.
pub const MAX_WHEN_EXPRESSION_DEPTH: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhenNode {
    Identifier(String),
    Not(Box<WhenNode>),
    And(Box<WhenNode>, Box<WhenNode>),
    Or(Box<WhenNode>, Box<WhenNode>),
}

impl WhenNode {
    /// The wire JSON, keys in schema order.
    pub fn to_json(&self) -> Value {
        match self {
            WhenNode::Identifier(name) => json!({ "type": "identifier", "name": name }),
            WhenNode::Not(node) => json!({ "type": "not", "node": node.to_json() }),
            WhenNode::And(left, right) => {
                json!({ "type": "and", "left": left.to_json(), "right": right.to_json() })
            }
            WhenNode::Or(left, right) => {
                json!({ "type": "or", "left": left.to_json(), "right": right.to_json() })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Token {
    And,
    Or,
    Not,
    Lparen,
    Rparen,
    Identifier(String),
}

/// JavaScript's `/\s/` whitespace set, which differs from Rust's `char::is_whitespace`.
fn is_js_whitespace(c: char) -> bool {
    (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}'
}

fn tokenize(expression: &str) -> Option<Vec<Token>> {
    let mut tokens = Vec::new();
    let mut chars = expression.chars().peekable();
    while let Some(current) = chars.next() {
        if is_js_whitespace(current) {
            continue;
        }
        match current {
            '&' => {
                if chars.next() != Some('&') {
                    return None;
                }
                tokens.push(Token::And);
            }
            '|' => {
                if chars.next() != Some('|') {
                    return None;
                }
                tokens.push(Token::Or);
            }
            '!' => tokens.push(Token::Not),
            '(' => tokens.push(Token::Lparen),
            ')' => tokens.push(Token::Rparen),
            _ if current.is_ascii_alphabetic() || current == '_' => {
                let mut name = String::new();
                name.push(current);
                while let Some(&next) = chars.peek() {
                    if next.is_ascii_alphanumeric() || next == '_' || next == '.' || next == '-' {
                        name.push(next);
                        chars.next();
                    } else {
                        break;
                    }
                }
                tokens.push(Token::Identifier(name));
            }
            _ => return None,
        }
    }
    Some(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    index: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.index)
    }

    fn parse_primary(&mut self, depth: usize) -> Option<WhenNode> {
        if depth > MAX_WHEN_EXPRESSION_DEPTH {
            return None;
        }
        match self.peek()? {
            Token::Identifier(name) => {
                let name = name.clone();
                self.index += 1;
                Some(WhenNode::Identifier(name))
            }
            Token::Lparen => {
                self.index += 1;
                let node = self.parse_or(depth + 1)?;
                if self.peek() != Some(&Token::Rparen) {
                    return None;
                }
                self.index += 1;
                Some(node)
            }
            _ => None,
        }
    }

    fn parse_unary(&mut self, depth: usize) -> Option<WhenNode> {
        let mut not_count = 0;
        while self.peek() == Some(&Token::Not) {
            self.index += 1;
            not_count += 1;
            if not_count > MAX_WHEN_EXPRESSION_DEPTH {
                return None;
            }
        }
        let mut node = self.parse_primary(depth)?;
        while not_count > 0 {
            node = WhenNode::Not(Box::new(node));
            not_count -= 1;
        }
        Some(node)
    }

    fn parse_and(&mut self, depth: usize) -> Option<WhenNode> {
        let mut left = self.parse_unary(depth)?;
        while self.peek() == Some(&Token::And) {
            self.index += 1;
            let right = self.parse_unary(depth)?;
            left = WhenNode::And(Box::new(left), Box::new(right));
        }
        Some(left)
    }

    fn parse_or(&mut self, depth: usize) -> Option<WhenNode> {
        let mut left = self.parse_and(depth)?;
        while self.peek() == Some(&Token::Or) {
            self.index += 1;
            let right = self.parse_and(depth)?;
            left = WhenNode::Or(Box::new(left), Box::new(right));
        }
        Some(left)
    }
}

/// `parseKeybindingWhenExpression`; `None` where Node returns `null`.
pub fn parse_when(expression: &str) -> Option<WhenNode> {
    let tokens = tokenize(expression)?;
    if tokens.is_empty() {
        return None;
    }
    let mut parser = Parser { tokens, index: 0 };
    let ast = parser.parse_or(0)?;
    if parser.index != parser.tokens.len() {
        return None;
    }
    Some(ast)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

    fn rendered(expression: &str) -> Option<String> {
        parse_when(expression).map(|node| serde_json::to_string(&node.to_json()).expect("render"))
    }

    #[test]
    fn parses_the_expressions_from_node() {
        let cases = [
            (
                "!terminalFocus",
                r#"{"type":"not","node":{"type":"identifier","name":"terminalFocus"}}"#,
            ),
            (
                "a && b || !c",
                r#"{"type":"or","left":{"type":"and","left":{"type":"identifier","name":"a"},"right":{"type":"identifier","name":"b"}},"right":{"type":"not","node":{"type":"identifier","name":"c"}}}"#,
            ),
            (
                "a || b && c",
                r#"{"type":"or","left":{"type":"identifier","name":"a"},"right":{"type":"and","left":{"type":"identifier","name":"b"},"right":{"type":"identifier","name":"c"}}}"#,
            ),
            (
                "(a || b) && c",
                r#"{"type":"and","left":{"type":"or","left":{"type":"identifier","name":"a"},"right":{"type":"identifier","name":"b"}},"right":{"type":"identifier","name":"c"}}"#,
            ),
            (
                "!!a",
                r#"{"type":"not","node":{"type":"not","node":{"type":"identifier","name":"a"}}}"#,
            ),
            (
                "!(a&&b)",
                r#"{"type":"not","node":{"type":"and","left":{"type":"identifier","name":"a"},"right":{"type":"identifier","name":"b"}}}"#,
            ),
            ("a.b-c_d", r#"{"type":"identifier","name":"a.b-c_d"}"#),
            (
                "a\u{a0}&&\u{a0}b",
                r#"{"type":"and","left":{"type":"identifier","name":"a"},"right":{"type":"identifier","name":"b"}}"#,
            ),
            ("\u{feff}a", r#"{"type":"identifier","name":"a"}"#),
        ];
        for (input, expected) in cases {
            assert_eq!(rendered(input).as_deref(), Some(expected), "{input:?}");
        }
    }

    #[test]
    fn rejects_what_node_rejects() {
        for input in [
            "a\u{85}&&b",
            "a &&",
            "a||",
            "(a",
            "a)",
            "()",
            "a b",
            "1a",
            "a & b",
            "   ",
            "",
        ] {
            assert_eq!(rendered(input), None, "{input:?}");
        }
    }

    #[test]
    fn not_chains_stop_at_the_depth_limit() {
        let accepted = format!("{}a", "!".repeat(MAX_WHEN_EXPRESSION_DEPTH));
        let mut node = parse_when(&accepted).expect("64 nots parse");
        let mut depth = 0;
        while let WhenNode::Not(inner) = node {
            depth += 1;
            node = *inner;
        }
        assert_eq!(depth, MAX_WHEN_EXPRESSION_DEPTH);
        assert_eq!(node, WhenNode::Identifier("a".to_string()));

        let rejected = format!("{}a", "!".repeat(MAX_WHEN_EXPRESSION_DEPTH + 1));
        assert_eq!(parse_when(&rejected), None);
    }

    #[test]
    fn parentheses_stop_at_the_depth_limit() {
        let accepted = format!(
            "{}{}{}",
            "(".repeat(MAX_WHEN_EXPRESSION_DEPTH),
            "a",
            ")".repeat(MAX_WHEN_EXPRESSION_DEPTH)
        );
        assert_eq!(
            rendered(&accepted).as_deref(),
            Some(r#"{"type":"identifier","name":"a"}"#)
        );

        let rejected = format!(
            "{}{}{}",
            "(".repeat(MAX_WHEN_EXPRESSION_DEPTH + 1),
            "a",
            ")".repeat(MAX_WHEN_EXPRESSION_DEPTH + 1)
        );
        assert_eq!(parse_when(&rejected), None);
    }
}
