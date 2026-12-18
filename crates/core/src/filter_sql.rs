//! Lower a small, checked SQL payload-filter subset to a Qdrant filter.
//!
//! Supported predicates: `field = value`, `!=`, `<`, `<=`, `>`, `>=`,
//! `IN (...)`, `BETWEEN a AND b`, `IS [NOT] NULL`, `IS [NOT] EMPTY`, with
//! `AND`, `OR`, `NOT`, and parentheses. Unknown syntax is rejected.

use qdrant_client::qdrant::{Condition, Filter, Range};

pub fn parse_filter_sql(text: &str) -> Result<Option<Filter>, String> {
    if text.trim().is_empty() {
        return Ok(None);
    }
    let tokens = lex(text)?;
    let mut parser = Parser { tokens, pos: 0 };
    let expr = parser.parse_or()?;
    if parser.pos != parser.tokens.len() {
        return Err(format!(
            "unexpected token {:?} in filter_sql",
            parser.tokens[parser.pos]
        ));
    }
    Ok(Some(expr.into_filter()))
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Ident(String),
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
    And,
    Or,
    Not,
    In,
    Is,
    Empty,
    Between,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    LParen,
    RParen,
    Comma,
}

fn lex(text: &str) -> Result<Vec<Token>, String> {
    let chars: Vec<char> = text.chars().collect();
    let mut tokens = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if ch.is_whitespace() {
            index += 1;
            continue;
        }
        if ch == '(' {
            tokens.push(Token::LParen);
            index += 1;
            continue;
        }
        if ch == ')' {
            tokens.push(Token::RParen);
            index += 1;
            continue;
        }
        if ch == ',' {
            tokens.push(Token::Comma);
            index += 1;
            continue;
        }
        if ch == '\'' {
            let (value, next) = lex_string(&chars, index + 1)?;
            tokens.push(Token::Str(value));
            index = next;
            continue;
        }
        if ch == '"' {
            let (value, next) = lex_quoted_ident(&chars, index + 1)?;
            tokens.push(Token::Ident(value));
            index = next;
            continue;
        }
        let two = chars.get(index + 1).copied();
        match (ch, two) {
            ('!', Some('=')) => {
                tokens.push(Token::Ne);
                index += 2;
                continue;
            }
            ('<', Some('>')) => {
                tokens.push(Token::Ne);
                index += 2;
                continue;
            }
            ('<', Some('=')) => {
                tokens.push(Token::Le);
                index += 2;
                continue;
            }
            ('>', Some('=')) => {
                tokens.push(Token::Ge);
                index += 2;
                continue;
            }
            ('=', _) => {
                tokens.push(Token::Eq);
                index += 1;
                continue;
            }
            ('<', _) => {
                tokens.push(Token::Lt);
                index += 1;
                continue;
            }
            ('>', _) => {
                tokens.push(Token::Gt);
                index += 1;
                continue;
            }
            _ => {}
        }
        if ch.is_ascii_digit()
            || (ch == '-'
                && two.is_some_and(|next| next.is_ascii_digit())
                && (tokens.is_empty()
                    || matches!(
                        tokens.last(),
                        Some(
                            Token::LParen
                                | Token::Comma
                                | Token::Eq
                                | Token::Ne
                                | Token::Lt
                                | Token::Le
                                | Token::Gt
                                | Token::Ge
                                | Token::And
                                | Token::Or
                                | Token::Not
                                | Token::In
                                | Token::Between
                        )
                    )))
        {
            let start = index;
            if ch == '-' {
                index += 1;
            }
            while index < chars.len()
                && (chars[index].is_ascii_digit()
                    || matches!(chars[index], '.' | 'e' | 'E' | '+' | '-'))
            {
                if matches!(chars[index], '+' | '-') && !matches!(chars[index - 1], 'e' | 'E') {
                    break;
                }
                index += 1;
            }
            let raw: String = chars[start..index].iter().collect();
            if !raw.contains(['.', 'e', 'E'])
                && let Ok(number) = raw.parse::<i64>()
            {
                tokens.push(Token::Int(number));
            } else {
                let number = raw
                    .parse::<f64>()
                    .map_err(|_| format!("invalid number {raw} in filter_sql"))?;
                if !number.is_finite() {
                    return Err(format!("non-finite number {raw} in filter_sql"));
                }
                tokens.push(Token::Float(number));
            }
            continue;
        }
        if ch.is_ascii_alphabetic() || ch == '_' {
            let start = index;
            index += 1;
            while index < chars.len()
                && (chars[index].is_ascii_alphanumeric() || matches!(chars[index], '_' | '.'))
            {
                index += 1;
            }
            let word: String = chars[start..index].iter().collect();
            if word.split('.').any(str::is_empty) {
                return Err(format!("invalid field path {word:?} in filter_sql"));
            }
            let upper = word.to_ascii_uppercase();
            let token = match upper.as_str() {
                "AND" => Token::And,
                "OR" => Token::Or,
                "NOT" => Token::Not,
                "IN" => Token::In,
                "IS" => Token::Is,
                "EMPTY" => Token::Empty,
                "BETWEEN" => Token::Between,
                "TRUE" => Token::Bool(true),
                "FALSE" => Token::Bool(false),
                "NULL" => Token::Null,
                _ => Token::Ident(word),
            };
            tokens.push(token);
            continue;
        }
        return Err(format!("unexpected character {ch:?} in filter_sql"));
    }
    Ok(tokens)
}

fn lex_string(chars: &[char], mut index: usize) -> Result<(String, usize), String> {
    let mut value = String::new();
    loop {
        let Some(&ch) = chars.get(index) else {
            return Err("unterminated string in filter_sql".to_string());
        };
        if ch == '\'' {
            if chars.get(index + 1) == Some(&'\'') {
                value.push('\'');
                index += 2;
                continue;
            }
            return Ok((value, index + 1));
        }
        value.push(ch);
        index += 1;
    }
}

fn lex_quoted_ident(chars: &[char], mut index: usize) -> Result<(String, usize), String> {
    let mut value = String::new();
    loop {
        let Some(&ch) = chars.get(index) else {
            return Err("unterminated quoted field in filter_sql".to_string());
        };
        if ch == '"' {
            if chars.get(index + 1) == Some(&'"') {
                value.push('"');
                index += 2;
                continue;
            }
            if value.is_empty() {
                return Err("empty quoted field in filter_sql".to_string());
            }
            return Ok((value, index + 1));
        }
        value.push(ch);
        index += 1;
    }
}

struct Parser {
    tokens: Vec<Token>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.pos)
    }

    fn take(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.pos).cloned();
        if token.is_some() {
            self.pos += 1;
        }
        token
    }

    fn parse_or(&mut self) -> Result<Expr, String> {
        let mut parts = vec![self.parse_and()?];
        while self.peek() == Some(&Token::Or) {
            self.take();
            parts.push(self.parse_and()?);
        }
        Ok(if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            Expr::Or(parts)
        })
    }

    fn parse_and(&mut self) -> Result<Expr, String> {
        let mut parts = vec![self.parse_not()?];
        while self.peek() == Some(&Token::And) {
            self.take();
            parts.push(self.parse_not()?);
        }
        Ok(if parts.len() == 1 {
            parts.pop().unwrap()
        } else {
            Expr::And(parts)
        })
    }

    fn parse_not(&mut self) -> Result<Expr, String> {
        if self.peek() == Some(&Token::Not) {
            self.take();
            let inner = self.parse_not()?;
            return Ok(Expr::Not(Box::new(inner)));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> Result<Expr, String> {
        if self.peek() == Some(&Token::LParen) {
            self.take();
            let expr = self.parse_or()?;
            if self.take() != Some(Token::RParen) {
                return Err("missing ')' in filter_sql".to_string());
            }
            return Ok(expr);
        }
        let Some(Token::Ident(field)) = self.take() else {
            return Err(format!(
                "expected a payload field in filter_sql, got {:?}",
                self.peek()
            ));
        };
        match self.take() {
            Some(Token::Eq) => self.eq_condition(&field, false),
            Some(Token::Ne) => self.eq_condition(&field, true),
            Some(Token::Lt) => self.range_condition(&field, "lt"),
            Some(Token::Le) => self.range_condition(&field, "lte"),
            Some(Token::Gt) => self.range_condition(&field, "gt"),
            Some(Token::Ge) => self.range_condition(&field, "gte"),
            Some(Token::In) => {
                if self.take() != Some(Token::LParen) {
                    return Err(format!("IN on {field} needs '('"));
                }
                let mut strings = Vec::new();
                let mut ints = Vec::new();
                let mut is_string = None;
                loop {
                    let literal = self.take_literal()?;
                    match literal {
                        Literal::Str(text) => {
                            if is_string == Some(false) {
                                return Err(format!("IN on {field} mixes strings and integers"));
                            }
                            is_string = Some(true);
                            strings.push(text);
                        }
                        Literal::Int(number) => {
                            if is_string == Some(true) {
                                return Err(format!("IN on {field} mixes strings and integers"));
                            }
                            is_string = Some(false);
                            ints.push(number);
                        }
                        _ => return Err(format!("IN on {field} needs string or integer literals")),
                    }
                    match self.take() {
                        Some(Token::Comma) => continue,
                        Some(Token::RParen) => break,
                        _ => return Err(format!("IN on {field} needs ')'")),
                    }
                }
                if strings.is_empty() && ints.is_empty() {
                    return Err(format!("IN on {field} needs at least one value"));
                }
                let condition = if !strings.is_empty() {
                    Condition::matches(field, strings)
                } else {
                    Condition::matches(field, ints)
                };
                Ok(Expr::Cond(Box::new(condition)))
            }
            Some(Token::Is) => {
                let negated = if self.peek() == Some(&Token::Not) {
                    self.take();
                    true
                } else {
                    false
                };
                let condition = match self.take() {
                    Some(Token::Null) => Condition::is_null(field),
                    Some(Token::Empty) => Condition::is_empty(field),
                    _ => return Err(format!("IS on {field} needs NULL or EMPTY")),
                };
                let expr = Expr::Cond(Box::new(condition));
                Ok(if negated {
                    Expr::Not(Box::new(expr))
                } else {
                    expr
                })
            }
            Some(Token::Between) => {
                let low = self.numeric_literal(&field, "BETWEEN lower")?;
                if self.take() != Some(Token::And) {
                    return Err(format!("BETWEEN on {field} needs AND"));
                }
                let high = self.numeric_literal(&field, "BETWEEN upper")?;
                Ok(Expr::Cond(Box::new(Condition::range(
                    field,
                    Range {
                        gte: Some(low),
                        lte: Some(high),
                        ..Range::default()
                    },
                ))))
            }
            other => Err(format!(
                "unsupported operator {other:?} on {field} in filter_sql"
            )),
        }
    }

    fn take_literal(&mut self) -> Result<Literal, String> {
        match self.take() {
            Some(Token::Str(text)) => Ok(Literal::Str(text)),
            Some(Token::Int(number)) => Ok(Literal::Int(number)),
            Some(Token::Float(number)) => Ok(Literal::Float(number)),
            Some(Token::Bool(flag)) => Ok(Literal::Bool(flag)),
            Some(Token::Null) => Ok(Literal::Null),
            other => Err(format!("expected a literal in filter_sql, got {other:?}")),
        }
    }

    fn numeric_literal(&mut self, field: &str, name: &str) -> Result<f64, String> {
        match self.take_literal()? {
            Literal::Int(number) => Ok(number as f64),
            Literal::Float(number) => Ok(number),
            _ => Err(format!("{name} on {field} must be a number")),
        }
    }

    fn eq_condition(&mut self, field: &str, negated: bool) -> Result<Expr, String> {
        let condition = match self.take_literal()? {
            Literal::Str(text) => Condition::matches(field, text),
            Literal::Bool(flag) => Condition::matches(field, flag),
            Literal::Int(number) => Condition::matches(field, number),
            Literal::Float(number) => Condition::range(
                field,
                Range {
                    gte: Some(number),
                    lte: Some(number),
                    ..Range::default()
                },
            ),
            Literal::Null => return Err(format!("{field} cannot equal NULL; use IS NULL")),
        };
        let expr = Expr::Cond(Box::new(condition));
        Ok(if negated {
            Expr::Not(Box::new(expr))
        } else {
            expr
        })
    }

    fn range_condition(&mut self, field: &str, op: &str) -> Result<Expr, String> {
        let value = self.numeric_literal(field, "range")?;
        let mut range = Range::default();
        match op {
            "lt" => range.lt = Some(value),
            "lte" => range.lte = Some(value),
            "gt" => range.gt = Some(value),
            "gte" => range.gte = Some(value),
            _ => return Err("bad range operator".to_string()),
        }
        Ok(Expr::Cond(Box::new(Condition::range(field, range))))
    }
}

enum Literal {
    Str(String),
    Int(i64),
    Float(f64),
    Bool(bool),
    Null,
}

enum Expr {
    Cond(Box<Condition>),
    And(Vec<Expr>),
    Or(Vec<Expr>),
    Not(Box<Expr>),
}

impl Expr {
    fn into_condition(self) -> Condition {
        match self {
            Expr::Cond(condition) => *condition,
            Expr::And(parts) => Condition::from(Filter {
                must: parts.into_iter().map(Self::into_condition).collect(),
                ..Filter::default()
            }),
            Expr::Or(parts) => Condition::from(Filter {
                should: parts.into_iter().map(Self::into_condition).collect(),
                ..Filter::default()
            }),
            Expr::Not(inner) => Condition::from(Filter {
                must_not: vec![inner.into_condition()],
                ..Filter::default()
            }),
        }
    }

    fn into_filter(self) -> Filter {
        match self {
            Expr::And(parts) => Filter {
                must: parts.into_iter().map(Self::into_condition).collect(),
                ..Filter::default()
            },
            Expr::Or(parts) => Filter {
                should: parts.into_iter().map(Self::into_condition).collect(),
                ..Filter::default()
            },
            Expr::Not(inner) => Filter {
                must_not: vec![inner.into_condition()],
                ..Filter::default()
            },
            Expr::Cond(condition) => Filter {
                must: vec![*condition],
                ..Filter::default()
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qdrant_client::qdrant::condition::ConditionOneOf;

    #[test]
    fn parses_and_range() {
        let filter = parse_filter_sql("year >= 2024 AND color = 'red'")
            .unwrap()
            .unwrap();
        assert_eq!(filter.must.len(), 2);
    }

    #[test]
    fn parses_or_not_paren_and_in() {
        let filter = parse_filter_sql(
            "(color = 'red' OR color = 'blue') AND NOT (year < 2020) AND id IN (1, 2, 3) AND tag IN ('a','b')",
        )
        .unwrap()
        .unwrap();
        assert_eq!(filter.must.len(), 4);
    }

    #[test]
    fn parses_null_empty_between_and_negative() {
        let filter = parse_filter_sql(
            "note IS NULL AND tag IS NOT EMPTY AND year BETWEEN 2020 AND 2024 AND score >= -1.5",
        )
        .unwrap()
        .unwrap();
        assert_eq!(filter.must.len(), 4);
    }

    #[test]
    fn rejects_bad_filter_sql() {
        assert!(parse_filter_sql("year >=").is_err());
        assert!(parse_filter_sql("year = 'a").is_err());
        assert!(parse_filter_sql("year LIKE '202%'").is_err());
        assert!(parse_filter_sql("year IN (1, 'a')").is_err());
        assert!(parse_filter_sql("year IN ()").is_err());
        assert!(parse_filter_sql("year IN (1, 2").is_err());
        assert!(parse_filter_sql("year IN (1, 2,)").is_err());
        assert!(parse_filter_sql("year IN (1 2)").is_err());
        assert!(parse_filter_sql("(year = 1").is_err());
        assert!(parse_filter_sql("year = 1 OR").is_err());
        assert!(parse_filter_sql("year BETWEEN 1 2").is_err());
        assert!(parse_filter_sql("year BETWEEN 1 AND").is_err());
        assert!(parse_filter_sql("a..b = 1").is_err());
        assert!(parse_filter_sql("a. = 1").is_err());
        assert!(parse_filter_sql("\"\" = 1").is_err());
        assert!(parse_filter_sql("\"unterminated = 1").is_err());
        assert!(parse_filter_sql("year = - 1").is_err());
        assert!(parse_filter_sql("year = 1e").is_err());
        assert!(parse_filter_sql("year = 1e999").is_err());
        assert!(parse_filter_sql("year = 1; DROP TABLE x").is_err());
        assert!(parse_filter_sql("year = NULL").is_err());
        assert!(parse_filter_sql("year IS 1").is_err());
    }

    #[test]
    fn precedence_binds_not_then_and_then_or() {
        let filter = parse_filter_sql("a = 1 OR b = 2 AND c = 3")
            .unwrap()
            .unwrap();
        assert_eq!(filter.must.len(), 0);
        assert_eq!(filter.should.len(), 2);
        let nested = &filter.should[1];
        let Some(ConditionOneOf::Filter(inner)) = &nested.condition_one_of else {
            panic!("expected the AND arm as a nested filter: {nested:?}");
        };
        assert_eq!(inner.must.len(), 2);

        let filter = parse_filter_sql("NOT a = 1 AND b = 2").unwrap().unwrap();
        assert_eq!(filter.must.len(), 2);
        let Some(ConditionOneOf::Filter(negated)) = &filter.must[0].condition_one_of else {
            panic!(
                "expected NOT as a nested must_not filter: {:?}",
                filter.must[0]
            );
        };
        assert_eq!(negated.must_not.len(), 1);

        let filter = parse_filter_sql("a = 1 AND (b = 2 OR c = 3)")
            .unwrap()
            .unwrap();
        assert_eq!(filter.must.len(), 2);
        let Some(ConditionOneOf::Filter(or)) = &filter.must[1].condition_one_of else {
            panic!("expected parenthesized OR as a nested filter");
        };
        assert_eq!(or.should.len(), 2);
    }

    #[test]
    fn quoted_identifiers_and_escaped_unicode_strings() {
        let filter = parse_filter_sql(
            "\"and\" = 'x' AND \"m\u{00fc}nchen\" = 'O''Brien''s caf\u{00e9}' AND \"a.b\" = 1",
        )
        .unwrap()
        .unwrap();
        assert_eq!(filter.must.len(), 3);
        let keys: Vec<&str> = filter
            .must
            .iter()
            .map(|condition| match &condition.condition_one_of {
                Some(ConditionOneOf::Field(field)) => field.key.as_str(),
                other => panic!("expected field condition, got {other:?}"),
            })
            .collect();
        assert_eq!(keys, vec!["and", "m\u{00fc}nchen", "a.b"]);
        let debug = format!("{:?}", filter.must[1]);
        assert!(debug.contains("O'Brien's caf\u{00e9}"), "{debug}");

        let filter = parse_filter_sql("author.name = 'Ann' AND year = 2024")
            .unwrap()
            .unwrap();
        assert_eq!(filter.must.len(), 2);
    }

    #[test]
    fn parses_bool_in_and_float_equality() {
        let filter = parse_filter_sql("ok = true AND missing IS NOT NULL AND id IN (1, 2)")
            .unwrap()
            .unwrap();
        assert_eq!(filter.must.len(), 3);
        let filter = parse_filter_sql("price = 1.5 AND score >= -1e-2")
            .unwrap()
            .unwrap();
        assert_eq!(filter.must.len(), 2);
    }

    #[test]
    fn in_requires_closing_parenthesis() {
        let filter = parse_filter_sql("tag IN ('a', 'b')").unwrap().unwrap();
        assert_eq!(filter.must.len(), 1);
        let error = parse_filter_sql("tag IN ('a', 'b'").unwrap_err();
        assert!(error.contains("needs ')'"), "{error}");
    }

    #[test]
    fn empty_is_absent() {
        assert!(parse_filter_sql("  ").unwrap().is_none());
    }
}
