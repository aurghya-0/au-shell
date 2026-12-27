//! Read-only integer arithmetic expansion parser and evaluator.

use super::Context;

const MAX_DEPTH: usize = 64;

/// Evaluates an arithmetic expression using shell variables as operands.
pub(crate) fn evaluate<C: Context>(ctx: &mut C, expression: &[u8]) -> Result<i64, String> {
    evaluate_depth(ctx, expression, 0)
}

fn evaluate_depth<C: Context>(ctx: &mut C, expression: &[u8], depth: usize) -> Result<i64, String> {
    if depth > MAX_DEPTH {
        return Err("arithmetic nesting depth exceeded".to_string());
    }
    if expression.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(0);
    }
    let mut parser = Parser {
        bytes: expression,
        pos: 0,
        ctx,
        depth,
    };
    let value = parser.parse_expression(1)?;
    parser.skip_whitespace();
    if parser.pos != parser.bytes.len() {
        return Err("invalid arithmetic expression".to_string());
    }
    Ok(value)
}

#[derive(Debug, Clone, Copy)]
enum BinaryOp {
    Or,
    And,
    BitOr,
    BitXor,
    BitAnd,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    Shl,
    Shr,
    Add,
    Sub,
    Mul,
    Div,
    Rem,
}

struct Parser<'a, 'c, C: Context> {
    bytes: &'a [u8],
    pos: usize,
    ctx: &'c mut C,
    depth: usize,
}

impl<C: Context> Parser<'_, '_, C> {
    fn parse_expression(&mut self, min_precedence: u8) -> Result<i64, String> {
        let mut lhs = self.parse_unary()?;
        loop {
            self.skip_whitespace();
            let Some((operator, precedence)) = self.peek_operator() else {
                break;
            };
            if precedence < min_precedence {
                break;
            }
            self.consume_operator(operator);
            let rhs = self.parse_expression(precedence + 1)?;
            lhs = apply_binary(operator, lhs, rhs)?;
        }
        Ok(lhs)
    }

    fn parse_unary(&mut self) -> Result<i64, String> {
        if self.depth >= MAX_DEPTH {
            return Err("arithmetic nesting depth exceeded".to_string());
        }
        self.skip_whitespace();
        let Some(&byte) = self.bytes.get(self.pos) else {
            return Err("unexpected end of arithmetic expression".to_string());
        };
        match byte {
            b'+' => {
                self.pos += 1;
                self.depth += 1;
                let value = self.parse_unary();
                self.depth -= 1;
                value
            }
            b'-' => {
                self.pos += 1;
                self.depth += 1;
                let value = self.parse_unary();
                self.depth -= 1;
                value.map(i64::wrapping_neg)
            }
            b'!' => {
                self.pos += 1;
                self.depth += 1;
                let value = self.parse_unary();
                self.depth -= 1;
                value.map(|value| i64::from(value == 0))
            }
            b'~' => {
                self.pos += 1;
                self.depth += 1;
                let value = self.parse_unary();
                self.depth -= 1;
                value.map(|value| !value)
            }
            _ => self.parse_primary(),
        }
    }

    fn parse_primary(&mut self) -> Result<i64, String> {
        self.skip_whitespace();
        let Some(&byte) = self.bytes.get(self.pos) else {
            return Err("unexpected end of arithmetic expression".to_string());
        };
        if byte == b'(' {
            self.pos += 1;
            self.depth += 1;
            if self.depth > MAX_DEPTH {
                return Err("arithmetic nesting depth exceeded".to_string());
            }
            let value = self.parse_expression(1);
            self.depth -= 1;
            let value = value?;
            self.skip_whitespace();
            if self.bytes.get(self.pos) != Some(&b')') {
                return Err("missing `)` in arithmetic expression".to_string());
            }
            self.pos += 1;
            return Ok(value);
        }
        if byte == b'$' || byte.is_ascii_digit() {
            if byte == b'$' {
                return self.parse_dollar_operand();
            }
            return self.parse_number();
        }
        if byte.is_ascii_alphabetic() || byte == b'_' {
            return self.parse_named_operand();
        }
        Err("invalid arithmetic expression".to_string())
    }

    fn parse_dollar_operand(&mut self) -> Result<i64, String> {
        let start = self.pos;
        self.pos += 1;
        if self.bytes.get(self.pos) == Some(&b'{') {
            self.pos += 1;
            let name_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos] != b'}' {
                self.pos += 1;
            }
            if self.bytes.get(self.pos) != Some(&b'}') {
                return Err("unterminated parameter in arithmetic expression".to_string());
            }
            let name = &self.bytes[name_start..self.pos];
            self.pos += 1;
            return self.lookup_operand(name);
        }
        let byte = *self
            .bytes
            .get(self.pos)
            .ok_or_else(|| "invalid arithmetic expression".to_string())?;
        if byte.is_ascii_alphabetic() || byte == b'_' {
            let name_start = self.pos;
            self.pos += 1;
            while self.pos < self.bytes.len()
                && (self.bytes[self.pos].is_ascii_alphanumeric() || self.bytes[self.pos] == b'_')
            {
                self.pos += 1;
            }
            let name = &self.bytes[name_start..self.pos];
            return self.lookup_operand(name);
        }
        if byte.is_ascii_digit() {
            self.pos += 1;
            let name = [byte];
            return self.lookup_operand(&name);
        }
        match byte {
            b'?' => {
                self.pos += 1;
                Ok(i64::from(self.ctx.last_status()))
            }
            b'#' => {
                self.pos += 1;
                Ok(self.ctx.positional().len() as i64)
            }
            b'!' => {
                self.pos += 1;
                Ok(self.ctx.last_bg_pid().map(i64::from).unwrap_or(0))
            }
            b'$' => {
                self.pos += 1;
                Ok(i64::from(self.ctx.process_id()))
            }
            _ => {
                self.pos = start;
                Err("invalid arithmetic expression".to_string())
            }
        }
    }

    fn parse_named_operand(&mut self) -> Result<i64, String> {
        let start = self.pos;
        while self.pos < self.bytes.len()
            && (self.bytes[self.pos].is_ascii_alphanumeric() || self.bytes[self.pos] == b'_')
        {
            self.pos += 1;
        }
        let name = &self.bytes[start..self.pos];
        self.lookup_operand(name)
    }

    fn lookup_operand(&mut self, name: &[u8]) -> Result<i64, String> {
        if name.iter().all(|byte| byte.is_ascii_digit()) {
            let index = std::str::from_utf8(name)
                .ok()
                .and_then(|text| text.parse::<usize>().ok())
                .ok_or_else(|| "invalid arithmetic operand".to_string())?;
            let value = if index == 0 {
                self.ctx.shell_name()
            } else {
                self.ctx
                    .positional()
                    .get(index - 1)
                    .cloned()
                    .unwrap_or_default()
            };
            return parse_value(&value);
        }
        let Some(value) = self.ctx.variable(name) else {
            return Ok(0);
        };
        if value.is_empty() {
            return Ok(0);
        }
        evaluate_depth(self.ctx, &value, self.depth + 1)
    }

    fn parse_number(&mut self) -> Result<i64, String> {
        let start = self.pos;
        let (radix, digits_start) = if self.bytes[self.pos] == b'0' {
            if matches!(self.bytes.get(self.pos + 1), Some(b'x' | b'X')) {
                self.pos += 2;
                (16, self.pos)
            } else if matches!(self.bytes.get(self.pos + 1), Some(b'0'..=b'9')) {
                self.pos += 1;
                (8, self.pos)
            } else {
                (10, self.pos)
            }
        } else {
            (10, self.pos)
        };
        while self.pos < self.bytes.len()
            && match radix {
                16 => self.bytes[self.pos].is_ascii_hexdigit(),
                8 => matches!(self.bytes[self.pos], b'0'..=b'7'),
                _ => self.bytes[self.pos].is_ascii_digit(),
            }
        {
            self.pos += 1;
        }
        if self.pos == digits_start {
            return Err("invalid arithmetic number".to_string());
        }
        let digits = std::str::from_utf8(&self.bytes[digits_start..self.pos])
            .map_err(|_| "invalid arithmetic number".to_string())?;
        let magnitude = u64::from_str_radix(digits, radix)
            .map_err(|_| "invalid arithmetic number".to_string())?;
        let _ = start;
        i64::try_from(magnitude).map_err(|_| "arithmetic number out of range".to_string())
    }

    fn peek_operator(&self) -> Option<(BinaryOp, u8)> {
        let rest = &self.bytes[self.pos..];
        let two = |a, b| rest.starts_with(&[a, b]);
        if two(b'|', b'|') {
            return Some((BinaryOp::Or, 1));
        }
        if two(b'&', b'&') {
            return Some((BinaryOp::And, 2));
        }
        if two(b'<', b'<') {
            return Some((BinaryOp::Shl, 8));
        }
        if two(b'>', b'>') {
            return Some((BinaryOp::Shr, 8));
        }
        if two(b'<', b'=') {
            return Some((BinaryOp::Le, 7));
        }
        if two(b'>', b'=') {
            return Some((BinaryOp::Ge, 7));
        }
        if two(b'=', b'=') {
            return Some((BinaryOp::Eq, 6));
        }
        if two(b'!', b'=') {
            return Some((BinaryOp::Ne, 6));
        }
        let byte = *rest.first()?;
        Some(match byte {
            b'|' => (BinaryOp::BitOr, 3),
            b'^' => (BinaryOp::BitXor, 4),
            b'&' => (BinaryOp::BitAnd, 5),
            b'<' => (BinaryOp::Lt, 7),
            b'>' => (BinaryOp::Gt, 7),
            b'+' => (BinaryOp::Add, 9),
            b'-' => (BinaryOp::Sub, 9),
            b'*' => (BinaryOp::Mul, 10),
            b'/' => (BinaryOp::Div, 10),
            b'%' => (BinaryOp::Rem, 10),
            _ => return None,
        })
    }

    fn consume_operator(&mut self, operator: BinaryOp) {
        self.pos += match operator {
            BinaryOp::Or
            | BinaryOp::And
            | BinaryOp::Eq
            | BinaryOp::Ne
            | BinaryOp::Le
            | BinaryOp::Ge
            | BinaryOp::Shl
            | BinaryOp::Shr => 2,
            _ => 1,
        };
    }

    fn skip_whitespace(&mut self) {
        while self
            .bytes
            .get(self.pos)
            .is_some_and(|byte| byte.is_ascii_whitespace())
        {
            self.pos += 1;
        }
    }
}

fn parse_value(bytes: &[u8]) -> Result<i64, String> {
    let trimmed = bytes.trim_ascii();
    if trimmed.is_empty() {
        return Ok(0);
    }
    let text = std::str::from_utf8(trimmed).map_err(|_| "invalid arithmetic value".to_string())?;
    if let Some(hex) = text.strip_prefix("0x").or_else(|| text.strip_prefix("0X")) {
        return i64::from_str_radix(hex, 16).map_err(|_| "invalid arithmetic value".to_string());
    }
    if text.len() > 1
        && text.starts_with('0')
        && text.bytes().all(|byte| matches!(byte, b'0'..=b'7'))
    {
        return i64::from_str_radix(&text[1..], 8)
            .map_err(|_| "invalid arithmetic value".to_string());
    }
    text.parse::<i64>()
        .map_err(|_| "invalid arithmetic value".to_string())
}

fn apply_binary(operator: BinaryOp, lhs: i64, rhs: i64) -> Result<i64, String> {
    Ok(match operator {
        BinaryOp::Or => i64::from(lhs != 0 || rhs != 0),
        BinaryOp::And => i64::from(lhs != 0 && rhs != 0),
        BinaryOp::BitOr => lhs | rhs,
        BinaryOp::BitXor => lhs ^ rhs,
        BinaryOp::BitAnd => lhs & rhs,
        BinaryOp::Eq => i64::from(lhs == rhs),
        BinaryOp::Ne => i64::from(lhs != rhs),
        BinaryOp::Lt => i64::from(lhs < rhs),
        BinaryOp::Le => i64::from(lhs <= rhs),
        BinaryOp::Gt => i64::from(lhs > rhs),
        BinaryOp::Ge => i64::from(lhs >= rhs),
        BinaryOp::Shl => lhs.wrapping_shl(rhs as u32),
        BinaryOp::Shr => lhs.wrapping_shr(rhs as u32),
        BinaryOp::Add => lhs.wrapping_add(rhs),
        BinaryOp::Sub => lhs.wrapping_sub(rhs),
        BinaryOp::Mul => lhs.wrapping_mul(rhs),
        BinaryOp::Div => {
            if rhs == 0 {
                return Err("division by zero".to_string());
            }
            lhs.wrapping_div(rhs)
        }
        BinaryOp::Rem => {
            if rhs == 0 {
                return Err("division by zero".to_string());
            }
            lhs.wrapping_rem(rhs)
        }
    })
}
