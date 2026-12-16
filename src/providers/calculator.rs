//! Safe arithmetic expression evaluator and calculator search provider.
//!
//! Supports `+ - * /`, parentheses, decimals, unary signs and standard operator
//! precedence. No `eval`, scripting engine, or code execution is involved.

use std::fmt;

use crate::search::provider::{ProviderError, ProviderRequest, SearchProvider};
use crate::search::query::{ParsedQuery, QueryMode};
use crate::search::result::{Action, ProviderId, ResultKind, SearchResult};

const MAX_EXPRESSION_CHARS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CalcError {
    Empty,
    TooLong,
    InvalidCharacter(char),
    InvalidNumber,
    UnexpectedToken(char),
    UnexpectedEnd,
    MissingClosingParen,
    TrailingInput,
    DivisionByZero,
    Overflow,
}

impl fmt::Display for CalcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("expression is empty"),
            Self::TooLong => f.write_str("expression is too long"),
            Self::InvalidCharacter(ch) => write!(f, "invalid character '{ch}'"),
            Self::InvalidNumber => f.write_str("invalid number"),
            Self::UnexpectedToken(ch) => write!(f, "unexpected token '{ch}'"),
            Self::UnexpectedEnd => f.write_str("incomplete expression"),
            Self::MissingClosingParen => f.write_str("missing closing parenthesis"),
            Self::TrailingInput => f.write_str("unexpected trailing input"),
            Self::DivisionByZero => f.write_str("division by zero"),
            Self::Overflow => f.write_str("numeric overflow"),
        }
    }
}

impl std::error::Error for CalcError {}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Token {
    Number(f64),
    Plus,
    Minus,
    Star,
    Slash,
    LParen,
    RParen,
}

/// Evaluates an arithmetic expression with standard precedence.
pub fn evaluate(input: &str) -> Result<f64, CalcError> {
    let tokens = tokenize(input)?;
    if tokens.is_empty() {
        return Err(CalcError::Empty);
    }
    let mut parser = Parser { tokens, pos: 0 };
    let value = parser.parse_expr()?;
    if parser.pos != parser.tokens.len() {
        return Err(CalcError::TrailingInput);
    }
    if !value.is_finite() {
        return Err(CalcError::Overflow);
    }
    Ok(value)
}

fn tokenize(input: &str) -> Result<Vec<Token>, CalcError> {
    let chars: Vec<char> = input
        .chars()
        .map(|ch| match ch {
            '×' => '*',
            '÷' => '/',
            '−' => '-',
            other => other,
        })
        .collect();
    if chars.len() > MAX_EXPRESSION_CHARS {
        return Err(CalcError::TooLong);
    }
    let mut tokens = Vec::new();
    let mut idx = 0usize;
    while idx < chars.len() {
        let ch = chars[idx];
        if ch.is_whitespace() {
            idx += 1;
            continue;
        }
        match ch {
            '+' => {
                tokens.push(Token::Plus);
                idx += 1;
            }
            '-' => {
                tokens.push(Token::Minus);
                idx += 1;
            }
            '*' => {
                tokens.push(Token::Star);
                idx += 1;
            }
            '/' => {
                tokens.push(Token::Slash);
                idx += 1;
            }
            '(' => {
                tokens.push(Token::LParen);
                idx += 1;
            }
            ')' => {
                tokens.push(Token::RParen);
                idx += 1;
            }
            '0'..='9' | '.' => {
                let start = idx;
                let mut dots = 0usize;
                let mut digits = 0usize;
                while idx < chars.len() && (chars[idx].is_ascii_digit() || chars[idx] == '.') {
                    if chars[idx] == '.' {
                        dots += 1;
                    } else {
                        digits += 1;
                    }
                    idx += 1;
                }
                if dots > 1 || digits == 0 {
                    return Err(CalcError::InvalidNumber);
                }
                let text: String = chars[start..idx].iter().collect();
                let value: f64 = text.parse().map_err(|_| CalcError::InvalidNumber)?;
                if !value.is_finite() {
                    return Err(CalcError::Overflow);
                }
                tokens.push(Token::Number(value));
            }
            other => return Err(CalcError::InvalidCharacter(other)),
        }
    }
    Ok(tokens)
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<Token> {
        self.tokens.get(self.pos).copied()
    }

    fn advance(&mut self) -> Option<Token> {
        let token = self.peek()?;
        self.pos += 1;
        Some(token)
    }

    fn parse_expr(&mut self) -> Result<f64, CalcError> {
        let mut lhs = self.parse_term()?;
        loop {
            match self.peek() {
                Some(Token::Plus) => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    lhs = finite(lhs + rhs)?;
                }
                Some(Token::Minus) => {
                    self.pos += 1;
                    let rhs = self.parse_term()?;
                    lhs = finite(lhs - rhs)?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_term(&mut self) -> Result<f64, CalcError> {
        let mut lhs = self.parse_factor()?;
        loop {
            match self.peek() {
                Some(Token::Star) => {
                    self.pos += 1;
                    let rhs = self.parse_factor()?;
                    lhs = finite(lhs * rhs)?;
                }
                Some(Token::Slash) => {
                    self.pos += 1;
                    let rhs = self.parse_factor()?;
                    if rhs == 0.0 {
                        return Err(CalcError::DivisionByZero);
                    }
                    lhs = finite(lhs / rhs)?;
                }
                _ => break,
            }
        }
        Ok(lhs)
    }

    fn parse_factor(&mut self) -> Result<f64, CalcError> {
        match self.advance() {
            Some(Token::Plus) => self.parse_factor(),
            Some(Token::Minus) => Ok(-self.parse_factor()?),
            Some(Token::Number(value)) => Ok(value),
            Some(Token::LParen) => {
                let value = self.parse_expr()?;
                match self.advance() {
                    Some(Token::RParen) => Ok(value),
                    Some(_) => Err(CalcError::MissingClosingParen),
                    None => Err(CalcError::MissingClosingParen),
                }
            }
            Some(Token::Star) | Some(Token::Slash) | Some(Token::RParen) => {
                Err(CalcError::UnexpectedToken(')'))
            }
            None => Err(CalcError::UnexpectedEnd),
        }
    }
}

fn finite(value: f64) -> Result<f64, CalcError> {
    if value.is_finite() {
        Ok(value)
    } else {
        Err(CalcError::Overflow)
    }
}

/// Formats a finite result compactly without floating point noise.
pub fn format_result(value: f64) -> String {
    if !value.is_finite() {
        return "Error".to_string();
    }
    if value == 0.0 {
        return "0".to_string();
    }
    if value.fract() == 0.0 && value.abs() < 1e15 {
        return format!("{}", value as i64);
    }
    if value.abs() >= 1e15 {
        return format!("{value:.12e}");
    }
    let mut text = format!("{value:.12}");
    if text.contains('.') {
        while text.ends_with('0') {
            text.pop();
        }
        if text.ends_with('.') {
            text.pop();
        }
    }
    if text == "-0" { "0".to_string() } else { text }
}

/// Returns true when the query looks like an arithmetic expression rather than plain text.
pub fn looks_like_expression(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > MAX_EXPRESSION_CHARS {
        return false;
    }
    let mut has_digit = false;
    let mut has_operator = false;
    for (idx, ch) in trimmed.chars().enumerate() {
        match ch {
            '0'..='9' => has_digit = true,
            '+' | '*' | '/' | '(' | ')' | '×' | '÷' | '%' => has_operator = true,
            '-' | '−' => {
                if idx > 0 {
                    has_operator = true;
                }
            }
            '.' | ' ' | '\t' => {}
            _ => return false,
        }
    }
    has_digit && has_operator
}

pub struct CalculatorProvider;

impl SearchProvider for CalculatorProvider {
    fn id(&self) -> ProviderId {
        ProviderId::CALCULATOR
    }

    fn display_name(&self) -> &'static str {
        "Calculator"
    }

    fn is_eligible(&self, query: &ParsedQuery) -> bool {
        query.mode() == QueryMode::Search && looks_like_expression(query.expression())
    }

    fn limit(&self) -> usize {
        1
    }

    fn search(&self, request: &ProviderRequest<'_>) -> Result<Vec<SearchResult>, ProviderError> {
        if request.cancel.is_cancelled() {
            return Ok(Vec::new());
        }
        let expression = request.query.expression();
        match evaluate(expression) {
            Ok(value) => {
                let formatted = format_result(value);
                let key = format!("calc:{}", request.query.normalized());
                let action = Action::CopyText(formatted.clone().into());
                Ok(vec![SearchResult::new(
                    ProviderId::CALCULATOR,
                    key,
                    formatted,
                    "Press Enter to copy · Ctrl+Enter to use",
                    ResultKind::Calculator,
                    1.0,
                    action,
                )])
            }
            Err(CalcError::DivisionByZero) => Ok(vec![SearchResult::new(
                ProviderId::CALCULATOR,
                format!("calc-error:{}", request.query.normalized()),
                "Division by zero",
                "Cannot divide by zero",
                ResultKind::CalculatorError,
                1.0,
                Action::None,
            )]),
            // Incomplete or invalid expressions simply produce no result while typing.
            Err(_) => Ok(Vec::new()),
        }
    }
}

/// Returns true if `uri` is one of the calculator-related result actions (used in tests).
#[cfg(test)]
fn calculator_copy_action(action: &Action) -> Option<&str> {
    match action {
        Action::CopyText(text) => Some(text.as_ref()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::cancellation::CancellationToken;

    #[test]
    fn precedence_parentheses_decimals_and_unary() {
        assert_eq!(evaluate("2 + 2 * 3").unwrap(), 8.0);
        assert_eq!(evaluate("(2 + 2) * 3").unwrap(), 12.0);
        assert_eq!(evaluate("10 - 4 - 2").unwrap(), 4.0);
        assert_eq!(evaluate("12 / 3 / 2").unwrap(), 2.0);
        assert_eq!(evaluate("1.5 * 2").unwrap(), 3.0);
        assert_eq!(evaluate(".5 + .25").unwrap(), 0.75);
        assert_eq!(evaluate("-5 + 2").unwrap(), -3.0);
        assert_eq!(evaluate("-(2 + 3) * -2").unwrap(), 10.0);
        assert_eq!(evaluate("2 * (3 + (4 - 1))").unwrap(), 12.0);
        assert_eq!(evaluate("6 × 7 ÷ 2").unwrap(), 21.0);
    }

    #[test]
    fn invalid_expressions_and_division_by_zero() {
        assert_eq!(evaluate(""), Err(CalcError::Empty));
        assert_eq!(evaluate("   "), Err(CalcError::Empty));
        assert_eq!(evaluate("1 / 0"), Err(CalcError::DivisionByZero));
        assert_eq!(evaluate("1 / (2 - 2)"), Err(CalcError::DivisionByZero));
        assert_eq!(evaluate("1 +"), Err(CalcError::UnexpectedEnd));
        assert_eq!(evaluate("(1 + 2"), Err(CalcError::MissingClosingParen));
        assert_eq!(evaluate("1 2"), Err(CalcError::TrailingInput));
        assert_eq!(evaluate("1..2"), Err(CalcError::InvalidNumber));
        assert_eq!(evaluate("."), Err(CalcError::InvalidNumber));
        assert!(matches!(
            evaluate("2 ^ 3"),
            Err(CalcError::InvalidCharacter('^'))
        ));
        assert!(matches!(
            evaluate("alert(1)"),
            Err(CalcError::InvalidCharacter('a'))
        ));
    }

    #[test]
    fn formatting_is_clean() {
        assert_eq!(format_result(8.0), "8");
        assert_eq!(format_result(-0.0), "0");
        assert_eq!(format_result(0.1 + 0.2), "0.3");
        assert_eq!(format_result(1.0 / 3.0), "0.333333333333");
        assert_eq!(format_result(2.5), "2.5");
    }

    #[test]
    fn expression_detection() {
        assert!(looks_like_expression("2+2"));
        assert!(looks_like_expression(" (1 + 2) * 3 "));
        assert!(!looks_like_expression(""));
        assert!(!looks_like_expression("chrome"));
        assert!(!looks_like_expression("42"));
        assert!(!looks_like_expression("-5"));
        assert!(!looks_like_expression("calc(1)"));
    }

    #[test]
    fn provider_returns_result_and_handles_division_by_zero() {
        let provider = CalculatorProvider;
        let cancel = CancellationToken::new();
        let query = ParsedQuery::parse("2+2*4");
        let results = provider
            .search(&ProviderRequest {
                query: &query,
                limit: 1,
                cancel: &cancel,
            })
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].title.as_ref(), "10");
        assert_eq!(results[0].kind, ResultKind::Calculator);
        assert_eq!(calculator_copy_action(&results[0].action), Some("10"));

        let query = ParsedQuery::parse("1/0");
        let results = provider
            .search(&ProviderRequest {
                query: &query,
                limit: 1,
                cancel: &cancel,
            })
            .unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].kind, ResultKind::CalculatorError);
        assert!(matches!(results[0].action, Action::None));

        let query = ParsedQuery::parse("2+");
        let results = provider
            .search(&ProviderRequest {
                query: &query,
                limit: 1,
                cancel: &cancel,
            })
            .unwrap();
        assert!(results.is_empty());
    }
}
