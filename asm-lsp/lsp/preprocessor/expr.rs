//! Full ISO C constant expression evaluator used for both `#if`/`#elif`
//! conditional evaluation and clangd-style constant value previews in macro hover.

use super::lexer::PPTokenKind;

/// A 64-bit integer value carrying C signedness semantics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConstVal {
    pub bits: u64,
    pub unsigned: bool,
}

impl ConstVal {
    #[must_use]
    pub const fn signed(v: i64) -> Self {
        Self {
            bits: v.cast_unsigned(),
            unsigned: false,
        }
    }

    #[must_use]
    pub const fn unsigned(v: u64) -> Self {
        Self {
            bits: v,
            unsigned: true,
        }
    }

    #[must_use]
    pub const fn is_truthy(self) -> bool {
        self.bits != 0
    }

    #[must_use]
    pub const fn as_i64(self) -> i64 {
        self.bits.cast_signed()
    }

    /// Formats the value in concise clangd style (e.g. `` `128` (`0x80`) `` or `` `4` ``).
    #[must_use]
    pub fn format_hover(self) -> String {
        if self.unsigned {
            if self.bits >= 10 {
                format!("`{}` (`0x{:x}`)", self.bits, self.bits)
            } else {
                format!("`{}`", self.bits)
            }
        } else {
            let v = self.as_i64();
            if v >= 10 {
                format!("`{v}` (`0x{v:x}`)")
            } else if v <= -10 {
                format!("`{v}` (`-0x{:x}`)", v.unsigned_abs())
            } else {
                format!("`{v}`")
            }
        }
    }
}

/// Minimal token view needed by the constant expression parser.
pub struct ExprTok<'a> {
    pub kind: PPTokenKind,
    pub text: &'a str,
}

/// Evaluates a C preprocessor `#if`/`#elif` expression (unknown identifiers evaluate to `0`).
#[must_use]
pub fn eval_pp_expr(tokens: &[ExprTok<'_>]) -> bool {
    let mut parser = ExprParser {
        tokens,
        pos: 0,
        allow_unknown_idents: true,
        had_error: false,
    };
    parser.parse_comma().is_truthy()
}

/// Evaluates a strict integer constant expression for hover/completion previews.
/// Returns `None` if any unresolved identifier, stray tokens, or syntax errors are present.
#[must_use]
pub fn eval_strict_const_expr(tokens: &[ExprTok<'_>]) -> Option<ConstVal> {
    let mut parser = ExprParser {
        tokens,
        pos: 0,
        allow_unknown_idents: false,
        had_error: false,
    };
    let val = parser.parse_ternary();
    (!parser.had_error && parser.pos == tokens.len()).then_some(val)
}

struct ExprParser<'a> {
    tokens: &'a [ExprTok<'a>],
    pos: usize,
    allow_unknown_idents: bool,
    had_error: bool,
}

impl<'a> ExprParser<'a> {
    fn peek(&self) -> Option<&'a ExprTok<'a>> {
        self.tokens.get(self.pos)
    }

    fn peek_text(&self) -> Option<&'a str> {
        self.peek().map(|t| t.text)
    }

    fn eat(&mut self, expected: &str) -> bool {
        if self.peek_text() == Some(expected) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn parse_comma(&mut self) -> ConstVal {
        let mut val = self.parse_ternary();
        while self.eat(",") {
            val = self.parse_ternary();
        }
        val
    }

    fn parse_ternary(&mut self) -> ConstVal {
        let cond = self.parse_logical_or();
        if !self.eat("?") {
            return cond;
        }
        let saved_err = self.had_error;
        let then_val = self.parse_comma();
        let then_err = self.had_error;
        if !self.eat(":") {
            self.had_error = true;
            return ConstVal::signed(0);
        }
        self.had_error = saved_err;
        let else_val = self.parse_ternary();
        let else_err = self.had_error;
        let unsigned = then_val.unsigned || else_val.unsigned;
        let (chosen, branch_err) = if cond.is_truthy() {
            (then_val, then_err)
        } else {
            (else_val, else_err)
        };
        self.had_error = saved_err || branch_err;
        ConstVal {
            bits: chosen.bits,
            unsigned,
        }
    }

    fn parse_logical_or(&mut self) -> ConstVal {
        let mut lhs = self.parse_logical_and();
        while self.eat("||") {
            let saved_err = self.had_error;
            let rhs = self.parse_logical_and();
            if lhs.is_truthy() {
                self.had_error = saved_err;
                lhs = ConstVal::signed(1);
            } else {
                lhs = ConstVal::signed(i64::from(rhs.is_truthy()));
            }
        }
        lhs
    }

    fn parse_logical_and(&mut self) -> ConstVal {
        let mut lhs = self.parse_bit_or();
        while self.eat("&&") {
            let saved_err = self.had_error;
            let rhs = self.parse_bit_or();
            if lhs.is_truthy() {
                lhs = ConstVal::signed(i64::from(rhs.is_truthy()));
            } else {
                self.had_error = saved_err;
                lhs = ConstVal::signed(0);
            }
        }
        lhs
    }

    fn parse_bit_or(&mut self) -> ConstVal {
        let mut lhs = self.parse_bit_xor();
        while self.eat("|") {
            let rhs = self.parse_bit_xor();
            lhs = ConstVal {
                bits: lhs.bits | rhs.bits,
                unsigned: lhs.unsigned || rhs.unsigned,
            };
        }
        lhs
    }

    fn parse_bit_xor(&mut self) -> ConstVal {
        let mut lhs = self.parse_bit_and();
        while self.eat("^") {
            let rhs = self.parse_bit_and();
            lhs = ConstVal {
                bits: lhs.bits ^ rhs.bits,
                unsigned: lhs.unsigned || rhs.unsigned,
            };
        }
        lhs
    }

    fn parse_bit_and(&mut self) -> ConstVal {
        let mut lhs = self.parse_equality();
        while self.eat("&") {
            let rhs = self.parse_equality();
            lhs = ConstVal {
                bits: lhs.bits & rhs.bits,
                unsigned: lhs.unsigned || rhs.unsigned,
            };
        }
        lhs
    }

    fn parse_equality(&mut self) -> ConstVal {
        let mut lhs = self.parse_relational();
        loop {
            if self.eat("==") {
                let rhs = self.parse_relational();
                lhs = ConstVal::signed(i64::from(lhs.bits == rhs.bits));
            } else if self.eat("!=") {
                let rhs = self.parse_relational();
                lhs = ConstVal::signed(i64::from(lhs.bits != rhs.bits));
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_relational(&mut self) -> ConstVal {
        let mut lhs = self.parse_shift();
        while let Some(op @ ("<" | "<=" | ">" | ">=")) = self.peek_text() {
            self.pos += 1;
            let rhs = self.parse_shift();
            let unsigned = lhs.unsigned || rhs.unsigned;
            let res = if unsigned {
                match op {
                    "<" => lhs.bits < rhs.bits,
                    "<=" => lhs.bits <= rhs.bits,
                    ">" => lhs.bits > rhs.bits,
                    _ => lhs.bits >= rhs.bits,
                }
            } else {
                match op {
                    "<" => lhs.as_i64() < rhs.as_i64(),
                    "<=" => lhs.as_i64() <= rhs.as_i64(),
                    ">" => lhs.as_i64() > rhs.as_i64(),
                    _ => lhs.as_i64() >= rhs.as_i64(),
                }
            };
            lhs = ConstVal::signed(i64::from(res));
        }
        lhs
    }

    fn parse_shift(&mut self) -> ConstVal {
        let mut lhs = self.parse_additive();
        loop {
            if self.eat("<<") {
                let rhs = self.parse_additive();
                let shift = (rhs.bits & 63) as u32;
                lhs = ConstVal {
                    bits: lhs.bits.wrapping_shl(shift),
                    unsigned: lhs.unsigned,
                };
            } else if self.eat(">>") {
                let rhs = self.parse_additive();
                let shift = (rhs.bits & 63) as u32;
                let bits = if lhs.unsigned {
                    lhs.bits.wrapping_shr(shift)
                } else {
                    lhs.as_i64().wrapping_shr(shift).cast_unsigned()
                };
                lhs = ConstVal {
                    bits,
                    unsigned: lhs.unsigned,
                };
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_additive(&mut self) -> ConstVal {
        let mut lhs = self.parse_multiplicative();
        loop {
            if self.eat("+") {
                let rhs = self.parse_multiplicative();
                lhs = ConstVal {
                    bits: lhs.bits.wrapping_add(rhs.bits),
                    unsigned: lhs.unsigned || rhs.unsigned,
                };
            } else if self.eat("-") {
                let rhs = self.parse_multiplicative();
                lhs = ConstVal {
                    bits: lhs.bits.wrapping_sub(rhs.bits),
                    unsigned: lhs.unsigned || rhs.unsigned,
                };
            } else {
                break;
            }
        }
        lhs
    }

    fn parse_multiplicative(&mut self) -> ConstVal {
        let mut lhs = self.parse_unary();
        while let Some(op @ ("*" | "/" | "%")) = self.peek_text() {
            self.pos += 1;
            let rhs = self.parse_unary();
            let unsigned = lhs.unsigned || rhs.unsigned;
            let bits = match op {
                "*" => lhs.bits.wrapping_mul(rhs.bits),
                "/" => {
                    if rhs.bits == 0 {
                        self.had_error = true;
                        0
                    } else if unsigned {
                        lhs.bits / rhs.bits
                    } else {
                        lhs.as_i64().wrapping_div(rhs.as_i64()).cast_unsigned()
                    }
                }
                _ => {
                    if rhs.bits == 0 {
                        self.had_error = true;
                        0
                    } else if unsigned {
                        lhs.bits % rhs.bits
                    } else {
                        lhs.as_i64().wrapping_rem(rhs.as_i64()).cast_unsigned()
                    }
                }
            };
            lhs = ConstVal { bits, unsigned };
        }
        lhs
    }

    fn parse_unary(&mut self) -> ConstVal {
        if self.eat("+") {
            return self.parse_unary();
        }
        if self.eat("-") {
            let v = self.parse_unary();
            return ConstVal {
                bits: v.bits.wrapping_neg(),
                unsigned: v.unsigned,
            };
        }
        if self.eat("~") {
            let v = self.parse_unary();
            return ConstVal {
                bits: !v.bits,
                unsigned: v.unsigned,
            };
        }
        if self.eat("!") {
            let v = self.parse_unary();
            return ConstVal::signed(i64::from(!v.is_truthy()));
        }
        self.parse_primary()
    }

    fn parse_primary(&mut self) -> ConstVal {
        if self.eat("(") {
            let val = self.parse_comma();
            if !self.eat(")") {
                self.had_error = true;
            }
            return val;
        }

        let Some(tok) = self.peek() else {
            self.had_error = true;
            return ConstVal::signed(0);
        };
        self.pos += 1;

        match tok.kind {
            PPTokenKind::Number => {
                if let Some(v) = parse_int_literal(tok.text) {
                    v
                } else {
                    self.had_error = true;
                    ConstVal::signed(0)
                }
            }
            PPTokenKind::CharLit => {
                if let Some(v) = parse_char_literal(tok.text) {
                    ConstVal::signed(v)
                } else {
                    self.had_error = true;
                    ConstVal::signed(0)
                }
            }
            PPTokenKind::Ident => {
                if tok.text == "true" {
                    ConstVal::signed(1)
                } else if tok.text == "false" || self.allow_unknown_idents {
                    ConstVal::signed(0)
                } else {
                    self.had_error = true;
                    ConstVal::signed(0)
                }
            }
            _ => {
                self.had_error = true;
                ConstVal::signed(0)
            }
        }
    }
}

fn parse_int_literal(raw: &str) -> Option<ConstVal> {
    if raw.is_empty() || !raw.as_bytes()[0].is_ascii_digit() {
        return None;
    }

    // Strip integer suffixes (`u`, `U`, `l`, `L`, `z`, `Z`) from the end
    let bytes = raw.as_bytes();
    let mut end = bytes.len();
    let mut unsigned = false;
    while end > 0 && matches!(bytes[end - 1], b'u' | b'U' | b'l' | b'L' | b'z' | b'Z') {
        if matches!(bytes[end - 1], b'u' | b'U') {
            unsigned = true;
        }
        end -= 1;
    }

    let core = &raw[..end];

    let (radix, digits) = core
        .strip_prefix("0x")
        .or_else(|| core.strip_prefix("0X"))
        .map_or_else(
            || {
                core.strip_prefix("0b")
                    .or_else(|| core.strip_prefix("0B"))
                    .map_or_else(
                        || {
                            if core.len() > 1 && core.starts_with('0') {
                                (8, &core[1..])
                            } else {
                                (10, core)
                            }
                        },
                        |bin| (2, bin),
                    )
            },
            |hex| (16, hex),
        );

    if digits.is_empty() {
        return None;
    }

    // Remove C23 digit separators `'` if present
    let bits = if digits.contains('\'') {
        let cleaned: String = digits.chars().filter(|&c| c != '\'').collect();
        u64::from_str_radix(&cleaned, radix).ok()?
    } else {
        u64::from_str_radix(digits, radix).ok()?
    };

    // Standard C: non-decimal literals exceeding i64::MAX promote to unsigned
    if !unsigned && radix != 10 && bits > i64::MAX as u64 {
        unsigned = true;
    }

    Some(ConstVal { bits, unsigned })
}

fn parse_char_literal(raw: &str) -> Option<i64> {
    let inner = raw.strip_prefix('\'')?.strip_suffix('\'')?;
    let bytes = inner.as_bytes();
    if bytes.is_empty() {
        return None;
    }
    if bytes[0] != b'\\' {
        return inner.chars().next().map(|c| i64::from(c as u32));
    }
    if bytes.len() < 2 {
        return None;
    }
    let val: u32 = match bytes[1] {
        b'n' => b'\n'.into(),
        b'r' => b'\r'.into(),
        b't' => b'\t'.into(),
        b'a' => 0x07,
        b'b' => 0x08,
        b'f' => 0x0c,
        b'v' => 0x0b,
        b'\\' => b'\\'.into(),
        b'\'' => b'\''.into(),
        b'"' => b'"'.into(),
        b'?' => b'?'.into(),
        b'x' => u32::from_str_radix(&inner[2..], 16).ok()?,
        b'0'..=b'7' => u32::from_str_radix(&inner[1..], 8).ok()?,
        other => other.into(),
    };
    Some(i64::from(val))
}
