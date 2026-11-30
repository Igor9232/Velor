//! pdfrust: a faster path through the content stream lexer for the most
//! common instructions: a known operator whose operands are all numbers.
//!
//! [`lex_numbers`] reads such an instruction exactly as `read_instruction`
//! does (same whitespace and comment skipping, the same number parser, the
//! same operand limit, the same operator reader) but keeps the numbers as
//! `Number`s instead of pushing `Object`s onto the operand stack, and
//! [`dispatch_numbers`] turns them into the `TypedInstruction` that
//! `TypedInstruction::dispatch` would give. Everything else (other operand
//! types, numbers only the full object parser accepts, unknown operators,
//! inline images, the cases where the lexer stops) is left to the ordinary
//! path, from the same offset.

use crate::byte_reader::Reader;
use crate::content::ops::*;
use crate::content::{OPERANDS_THRESHOLD, Operator};
use crate::object::Number;
use crate::object::name::Name;
use crate::reader::ReaderExt;
use alloc::vec::Vec;

/// The operators the typed iterator knows (`TypedInstruction::dispatch`).
/// An instruction a worker lexed hands out its operator as one of these
/// (the same bytes as in the stream, so the same `Operator`), and the
/// consumer does not touch the stream for it.
pub(crate) const OPERATORS: [&[u8]; 70] = [
    b"BX", b"EX", b"q", b"Q", b"cm", b"w", b"J", b"j", b"M", b"d", b"ri", b"i", b"gs", b"m", b"l", b"c", b"v",
    b"y", b"h", b"re", b"S", b"s", b"f", b"F", b"f*", b"B", b"B*", b"b", b"b*", b"n", b"W", b"W*", b"CS", b"cs",
    b"SC", b"SCN", b"sc", b"scn", b"G", b"g", b"RG", b"rg", b"K", b"k", b"sh", b"Do", b"BI", b"Tc", b"Tw", b"Tz",
    b"TL", b"Tf", b"Tr", b"Ts", b"BT", b"ET", b"Td", b"TD", b"Tm", b"T*", b"Tj", b"'", b"TJ", b"d0", b"d1",
    b"MP", b"DP", b"BMC", b"BDC", b"EMC",
];

/// `LexedOp::op` of an instruction the consumer reads again itself.
pub(crate) const READ: u8 = u8::MAX;

/// An operator of at most 3 bytes as a number (its length in the top byte).
const fn op_key(name: &[u8]) -> u32 {
    let mut k = (name.len() as u32) << 24;
    let mut i = 0;
    while i < name.len() && i < 3 {
        k |= (name[i] as u32) << (16 - 8 * i);
        i += 1;
    }
    k
}

/// The keys of [`OPERATORS`], sorted, with their index.
const OPERATOR_KEYS: [(u32, u8); 70] = {
    let mut keys = [(0u32, 0u8); 70];
    let mut i = 0;
    while i < 70 {
        keys[i] = (op_key(OPERATORS[i]), i as u8);
        i += 1;
    }
    // Insertion sort (at compile time).
    let mut a = 1;
    while a < 70 {
        let mut b = a;
        while b > 0 && keys[b - 1].0 > keys[b].0 {
            let t = keys[b - 1];
            keys[b - 1] = keys[b];
            keys[b] = t;
            b -= 1;
        }
        a += 1;
    }
    keys
};

/// The index of `name` in [`OPERATORS`], or [`READ`].
#[inline]
fn op_index(name: &[u8]) -> u8 {
    if name.is_empty() || name.len() > 3 {
        return READ;
    }
    let key = op_key(name);
    match OPERATOR_KEYS.binary_search_by_key(&key, |k| k.0) {
        Ok(i) => OPERATOR_KEYS[i].1,
        Err(_) => READ,
    }
}

/// The operator `OPERATORS[op]`.
#[inline]
pub(crate) fn operator(op: u8) -> Operator<'static> {
    Operator(Name::new_unescaped(OPERATORS[op as usize]))
}

/// The index of `name` in [`OPERATORS`] (at compile time).
const fn op_const(name: &[u8]) -> u8 {
    let mut i = 0;
    while i < OPERATORS.len() {
        let o = OPERATORS[i];
        if o.len() == name.len() {
            let mut k = 0;
            while k < o.len() && o[k] == name[k] {
                k += 1;
            }
            if k == o.len() {
                return i as u8;
            }
        }
        i += 1;
    }
    panic!("not an operator");
}

const OP_UBUX: u8 = op_const(b"BX");
const OP_UEUX: u8 = op_const(b"EX");
const OP_Q: u8 = op_const(b"q");
const OP_UQ: u8 = op_const(b"Q");
const OP_H: u8 = op_const(b"h");
const OP_US: u8 = op_const(b"S");
const OP_S: u8 = op_const(b"s");
const OP_F: u8 = op_const(b"f");
const OP_UF: u8 = op_const(b"F");
const OP_FSTAR: u8 = op_const(b"f*");
const OP_UB: u8 = op_const(b"B");
const OP_UBSTAR: u8 = op_const(b"B*");
const OP_B: u8 = op_const(b"b");
const OP_BSTAR: u8 = op_const(b"b*");
const OP_N: u8 = op_const(b"n");
const OP_UW: u8 = op_const(b"W");
const OP_UWSTAR: u8 = op_const(b"W*");
const OP_UBUT: u8 = op_const(b"BT");
const OP_UEUT: u8 = op_const(b"ET");
const OP_UTSTAR: u8 = op_const(b"T*");
const OP_UEUMUC: u8 = op_const(b"EMC");
const OP_W: u8 = op_const(b"w");
const OP_UJ: u8 = op_const(b"J");
const OP_J: u8 = op_const(b"j");
const OP_UM: u8 = op_const(b"M");
const OP_I: u8 = op_const(b"i");
const OP_UG: u8 = op_const(b"G");
const OP_G: u8 = op_const(b"g");
const OP_UTC: u8 = op_const(b"Tc");
const OP_UTW: u8 = op_const(b"Tw");
const OP_UTZ: u8 = op_const(b"Tz");
const OP_UTUL: u8 = op_const(b"TL");
const OP_UTR: u8 = op_const(b"Tr");
const OP_UTS: u8 = op_const(b"Ts");
const OP_M: u8 = op_const(b"m");
const OP_L: u8 = op_const(b"l");
const OP_UTD: u8 = op_const(b"Td");
const OP_UTUD: u8 = op_const(b"TD");
const OP_D0: u8 = op_const(b"d0");
const OP_URUG: u8 = op_const(b"RG");
const OP_RG: u8 = op_const(b"rg");
const OP_V: u8 = op_const(b"v");
const OP_Y: u8 = op_const(b"y");
const OP_RE: u8 = op_const(b"re");
const OP_UK: u8 = op_const(b"K");
const OP_K: u8 = op_const(b"k");
const OP_CM: u8 = op_const(b"cm");
const OP_C: u8 = op_const(b"c");
const OP_UTM: u8 = op_const(b"Tm");
const OP_D1: u8 = op_const(b"d1");
const OP_USUC: u8 = op_const(b"SC");
const OP_SC: u8 = op_const(b"sc");
const OP_USUCUN: u8 = op_const(b"SCN");
const OP_SCN: u8 = op_const(b"scn");

/// What `TypedInstruction::dispatch` makes of the instruction with operator
/// `OPERATORS[op]` and the operands `nums` (all numbers), for the operators
/// whose operands are all numbers; `None` for every other case (other
/// operators, too few operands), which the caller leaves to `dispatch`.
/// Same operand selection as the `op*!` macros: the last `n` operands.
#[inline]
pub(crate) fn dispatch_numbers<'b, 'a>(op: u8, nums: &[Number]) -> Option<TypedInstruction<'b, 'a>> {
    let get = |n: usize, i: usize| nums.get(nums.len().saturating_sub(n) + i).copied();
    Some(match op {
        OP_UBUX => BeginCompatibility.into(),
        OP_UEUX => EndCompatibility.into(),
        OP_Q => SaveState.into(),
        OP_UQ => RestoreState.into(),
        OP_H => ClosePath.into(),
        OP_US => StrokePath.into(),
        OP_S => CloseAndStrokePath.into(),
        OP_F => FillPathNonZero.into(),
        OP_UF => FillPathNonZeroCompatibility.into(),
        OP_FSTAR => FillPathEvenOdd.into(),
        OP_UB => FillAndStrokeNonZero.into(),
        OP_UBSTAR => FillAndStrokeEvenOdd.into(),
        OP_B => CloseFillAndStrokeNonZero.into(),
        OP_BSTAR => CloseFillAndStrokeEvenOdd.into(),
        OP_N => EndPath.into(),
        OP_UW => ClipNonZero.into(),
        OP_UWSTAR => ClipEvenOdd.into(),
        OP_UBUT => BeginText.into(),
        OP_UEUT => EndText.into(),
        OP_UTSTAR => NextLineUsingLeading.into(),
        OP_UEUMUC => EndMarkedContent.into(),
        OP_W => LineWidth(get(1, 0)?).into(),
        OP_UJ => LineCap(get(1, 0)?).into(),
        OP_J => LineJoin(get(1, 0)?).into(),
        OP_UM => MiterLimit(get(1, 0)?).into(),
        OP_I => FlatnessTolerance(get(1, 0)?).into(),
        OP_UG => StrokeColorDeviceGray(get(1, 0)?).into(),
        OP_G => NonStrokeColorDeviceGray(get(1, 0)?).into(),
        OP_UTC => CharacterSpacing(get(1, 0)?).into(),
        OP_UTW => WordSpacing(get(1, 0)?).into(),
        OP_UTZ => HorizontalScaling(get(1, 0)?).into(),
        OP_UTUL => TextLeading(get(1, 0)?).into(),
        OP_UTR => TextRenderingMode(get(1, 0)?).into(),
        OP_UTS => TextRise(get(1, 0)?).into(),
        OP_M => MoveTo(get(2, 0)?, get(2, 1)?).into(),
        OP_L => LineTo(get(2, 0)?, get(2, 1)?).into(),
        OP_UTD => NextLine(get(2, 0)?, get(2, 1)?).into(),
        OP_UTUD => NextLineAndSetLeading(get(2, 0)?, get(2, 1)?).into(),
        OP_D0 => ColorGlyph(get(2, 0)?, get(2, 1)?).into(),
        OP_URUG => StrokeColorDeviceRgb(get(3, 0)?, get(3, 1)?, get(3, 2)?).into(),
        OP_RG => NonStrokeColorDeviceRgb(get(3, 0)?, get(3, 1)?, get(3, 2)?).into(),
        OP_V => CubicStartTo(get(4, 0)?, get(4, 1)?, get(4, 2)?, get(4, 3)?).into(),
        OP_Y => CubicEndTo(get(4, 0)?, get(4, 1)?, get(4, 2)?, get(4, 3)?).into(),
        OP_RE => RectPath(get(4, 0)?, get(4, 1)?, get(4, 2)?, get(4, 3)?).into(),
        OP_UK => StrokeColorCmyk(get(4, 0)?, get(4, 1)?, get(4, 2)?, get(4, 3)?).into(),
        OP_K => NonStrokeColorCmyk(get(4, 0)?, get(4, 1)?, get(4, 2)?, get(4, 3)?).into(),
        OP_CM => Transform(get(6, 0)?, get(6, 1)?, get(6, 2)?, get(6, 3)?, get(6, 4)?, get(6, 5)?).into(),
        OP_C => CubicTo(get(6, 0)?, get(6, 1)?, get(6, 2)?, get(6, 3)?, get(6, 4)?, get(6, 5)?).into(),
        OP_UTM => SetTextMatrix(get(6, 0)?, get(6, 1)?, get(6, 2)?, get(6, 3)?, get(6, 4)?, get(6, 5)?).into(),
        OP_D1 => ShapeGlyph(get(6, 0)?, get(6, 1)?, get(6, 2)?, get(6, 3)?, get(6, 4)?, get(6, 5)?).into(),
        OP_USUC => StrokeColor(nums.iter().copied().collect()).into(),
        OP_SC => NonStrokeColor(nums.iter().copied().collect()).into(),
        OP_USUCUN => StrokeColorNamed(nums.iter().copied().collect(), None).into(),
        OP_SCN => NonStrokeColorNamed(nums.iter().copied().collect(), None).into(),
        _ => return None,
    })
}


const OP_BI: u8 = op_const(b"BI");

/// Read the instruction at `r` if it is a known operator (not `BI`) with
/// only numbers as operands that `Number::read_simple` reads, appending the
/// numbers to `nums` and moving `r` past it; its operator index. `None`
/// otherwise, with `r` and `nums` unchanged: then the ordinary lexer must
/// read the instruction (it may also stop there).
#[inline]
pub(crate) fn lex_numbers(r: &mut Reader<'_>, nums: &mut Vec<Number>) -> Option<u8> {
    let base = nums.len();
    let op = lex_numbers_inner(r, nums);
    if op.is_none() {
        nums.truncate(base);
    }
    op
}

#[inline(always)]
fn lex_numbers_inner(r: &mut Reader<'_>, nums: &mut Vec<Number>) -> Option<u8> {
    let base = nums.len();
    // The same steps as `read_instruction`, on a copy of the reader.
    let mut cur = r.clone();
    loop {
        cur.skip_white_spaces_and_comments();
        let first = cur.peek_byte()?;
        if matches!(first, b'.' | b'+' | b'-' | b'0'..=b'9') {
            // `read_instruction` takes what `read_simple` reads, else the
            // full object parser (left to it).
            let n = Number::read_simple(&mut cur)?;
            if nums.len() - base >= OPERANDS_THRESHOLD {
                // The operand stack would overflow: the lexer stops there.
                return None;
            }
            nums.push(n);
            continue;
        }
        if matches!(first, b'/' | b'[' | b'<' | b'(') {
            return None;
        }
        let operator = cur.read_without_context::<Operator<'_>>()?;
        let op = op_index(operator.as_ref());
        if op == READ || op == OP_BI {
            return None;
        }
        *r = cur;
        return Some(op);
    }
}

#[cfg(test)]
pub(crate) mod pdfrust_tests {
    use super::*;
    use crate::content::{Stack, TypedIter};
    use crate::object::Object;
    use alloc::format;
    use alloc::string::String;

    #[test]
    fn operator_indices() {
        for (i, op) in OPERATORS.iter().enumerate() {
            assert_eq!(op_index(op) as usize, i);
            assert_eq!(op_const(op) as usize, i);
        }
        for op in [&b""[..], b"x", b"qq", b"BDCX", b"Tj ", b"\"", b"r", b"ff", b"f**"] {
            assert_eq!(op_index(op), READ, "{op:?}");
        }
    }

    /// `dispatch_numbers` gives what `dispatch` gives whenever it gives
    /// anything, for every operator and operand count.
    #[test]
    fn dispatch_numbers_matches_dispatch() {
        use crate::content::{Instruction, TypedInstruction};
        let pool = [Number::from_i32(3), Number::from_f32(-1.5), Number::from_i32(-7), Number::from_f32(0.25)];
        let mut some = 0;
        for op in 0..OPERATORS.len() as u8 {
            for n in 0..9 {
                let nums: Vec<Number> = (0..n).map(|k| pool[(k + op as usize) % 4]).collect();
                let mut stack = Stack::new();
                for x in &nums {
                    stack.push(Object::Number(*x)).unwrap();
                }
                let operator = operator(op);
                let want = TypedInstruction::dispatch(&Instruction { operands: &stack, operator: &operator });
                if let Some(got) = dispatch_numbers(op, &nums) {
                    some += 1;
                    assert_eq!(format!("{:?}", Some(got)), format!("{want:?}"), "{:?} with {n}", OPERATORS[op as usize]);
                }
            }
        }
        assert!(some > 300, "{some}");
    }


    fn typed(mut iter: TypedIter<'_>) -> Vec<String> {
        let mut out = Vec::new();
        let mut nones = 0;
        while nones < 3 {
            match iter.next() {
                Some(i) => out.push(format!("{i:?}")),
                None => {
                    out.push(String::from("<none>"));
                    nones += 1;
                }
            }
        }
        out
    }

    /// The typed iterator with the fast path gives what it gives without.
    pub(crate) fn check_fast(data: &[u8]) {
        let mut slow = TypedIter::new(data);
        slow.untyped.fast = false;
        assert_eq!(typed(TypedIter::new(data)), typed(slow), "{:?}", String::from_utf8_lossy(data));
    }

    #[test]
    fn fast_path_gives_the_same_instructions() {
        let mut data = Vec::new();
        for (i, op) in OPERATORS.iter().enumerate() {
            for n in 0..9 {
                for k in 0..n {
                    data.extend_from_slice(format!("{}{} ", if (i + k) % 3 == 0 { "-" } else { "" }, (i * 7 + k * 13) as f64 / 4.0).as_bytes());
                }
                data.extend_from_slice(op);
                data.extend_from_slice(b"
");
            }
        }
        check_fast(&data);
        for s in [
            &b"1 2 m 3 4 l 5 6 7 8 9 10 c h f"[..],
            b"1 2 m 3 4 l", b"1 2.5.5 m 3 4 l", b"1 2 12x m 3 4 l", b"1 2 m%comment
3 4 l\rS",
            b"1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 sc 1 g",
            b"1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 sc 1 g",
            b"0.5 /P0 scn 1 0 0 RG 2 /Name Do 3 Tf /F1 12 Tf", b"1 2 m ) 3 4 l", b"1 2 m 3 4 l }", b"- + . m 1 l",
            b"1 2 r#65 3 4 l", b"1 2 BI /W 1 /H 1 ID \x00 EI 3 4 m", b"1 2 x 3 4 m", b"1234567890123456789 2 m 1 1 l",
            b"q 1 0 0 1 0 0 cm 0 g 0 0 10 10 re f Q", b"", b"   ", b"1", b"m", b"1 2 m 3 4",
        ] {
            check_fast(s);
        }
    }
}
