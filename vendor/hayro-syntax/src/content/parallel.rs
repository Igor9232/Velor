//! pdfrust: lexing a large content stream on other threads while it is
//! being interpreted.
//!
//! The stream is cut into chunks at guessed positions (after a line break
//! near every [`CHUNK`] bytes). Worker threads ([`ParallelLexer::work`]) run
//! the ordinary lexer ([`read_instruction`]) over each chunk, from its start
//! until they have passed the start of the next chunk, and keep what an
//! instruction with a known operator and only numbers as operands needs
//! (the operator as an index into [`OPERATORS`], and the numbers); for any
//! other instruction only where it ends. The consuming iterator
//! ([`Consumer`], inside `UntypedIter`) hands these out, and reads every
//! other instruction itself with the same lexer from the same offset.
//! `TypedIter` turns a handed-out instruction into its typed form directly
//! ([`dispatch_numbers`], the value `TypedInstruction::dispatch` gives),
//! without the operand stack: building the stack of `Object`s cost about as
//! much as lexing.
//!
//! Workers stay at most a few chunks ahead of the consumer (bounded
//! memory). A chunk no worker has started when the consumer needs it is
//! lexed by the consumer itself, so it never waits for a thread that is not
//! running (no deadlock, also without any worker).
//!
//! Why the result is exactly the sequential one: the lexer's state between
//! two instructions is nothing but the read offset (the operand stack is
//! cleared, `Reader` is data + offset), so lexing from an offset where the
//! sequential lexer also starts an instruction yields the same instructions
//! from there on. A guessed chunk start may lie inside a string, a comment
//! or inline image data; then the worker's first instructions are garbage.
//! They are never used: the consumer continues in a chunk only at an offset
//! where the previous chunk (or its own sequential reading) ended an
//! instruction *and* the chunk's worker started one, and from that offset on
//! both are the same lexer. If no such offset is found, the consumer lexes
//! sequentially until it reaches one. Where the lexer stops (the iterator
//! returns `None`: end of data, too many operands, an unreadable operator),
//! the consumer leaves the instruction to the sequential lexer, which stops
//! the same way.

use crate::byte_reader::Reader;
use crate::content::fast::{READ, lex_numbers};
use crate::content::{Stack, read_instruction};
use crate::object::Number;
use alloc::boxed::Box;
use alloc::vec::Vec;
use std::sync::{Arc, Condvar, Mutex};

/// Nominal chunk size in bytes.
const CHUNK: usize = 128 * 1024;

/// One instruction of a lexed chunk.
#[derive(Clone, Copy)]
struct LexedOp {
    /// Offset after the instruction (= start of the next one).
    end: u32,
    /// First of its numbers in `Chunk::nums`.
    num_start: u32,
    /// Index in [`OPERATORS`] for an instruction with only numbers as
    /// operands (handed out as is), else [`READ`].
    op: u8,
    num_len: u8,
}

/// The instructions of one chunk, from `start` on.
struct Chunk {
    start: u32,
    ops: Vec<LexedOp>,
    nums: Vec<Number>,
}

impl Chunk {
    /// Offset of the start of instruction `i` (`i == ops.len()`: where the
    /// last one ended).
    #[inline]
    fn boundary(&self, i: usize) -> u32 {
        if i == 0 { self.start } else { self.ops[i - 1].end }
    }

    fn last_boundary(&self) -> u32 {
        self.boundary(self.ops.len())
    }

    /// The instruction index starting at `offset`, if any.
    fn find(&self, offset: u32) -> Option<usize> {
        if offset == self.start {
            return Some(0);
        }
        self.ops.binary_search_by_key(&offset, |o| o.end).ok().map(|i| i + 1)
    }
}

/// Lex `data[start..]` until past `limit` into `chunk` (a recycled one, or
/// a new one).
fn lex_chunk(data: &[u8], start: usize, limit: usize, chunk: Option<Box<Chunk>>) -> Box<Chunk> {
    let mut chunk = chunk.unwrap_or_else(|| {
        // Room for the usual density of a page description (about 25 bytes
        // per instruction, 10 per operand).
        let len = limit.saturating_sub(start);
        Box::new(Chunk { start: 0, ops: Vec::with_capacity(len / 16), nums: Vec::with_capacity(len / 8) })
    });
    chunk.start = start as u32;
    chunk.ops.clear();
    chunk.nums.clear();
    let mut r = Reader::new_with(data, start);
    let mut stack = Stack::new();
    while r.offset() < limit {
        let num_start = chunk.nums.len() as u32;
        if let Some(op) = lex_numbers(&mut r, &mut chunk.nums) {
            let num_len = (chunk.nums.len() as u32 - num_start) as u8;
            chunk.ops.push(LexedOp { end: r.offset() as u32, num_start, op, num_len });
            continue;
        }
        stack.clear();
        if read_instruction(&mut r, &mut stack).is_none() {
            // The lexer stops here; the consumer lets the sequential lexer
            // find that out again.
            break;
        }
        chunk.ops.push(LexedOp { end: r.offset() as u32, num_start, op: READ, num_len: 0 });
    }
    chunk
}

enum Slot {
    Pending,
    Running,
    Done(Box<Chunk>),
    /// The worker panicked: no instructions.
    Failed,
    Taken,
}

struct State {
    slots: Vec<Slot>,
    /// Next chunk a worker looks at.
    next_claim: usize,
    /// The chunk the consumer is at (workers stay within a window ahead).
    consumer: usize,
    cancelled: bool,
    /// Chunks the consumer is done with, for the workers to fill again (the
    /// same few buffers for the whole stream instead of new memory for
    /// every chunk).
    pool: Vec<Box<Chunk>>,
}

struct Shared {
    data_ptr: usize,
    data_len: usize,
    /// Chunk `k` is lexed from `starts[k]` until past `starts[k + 1]`
    /// (`starts[n]` is the end of the data).
    starts: Vec<u32>,
    window: usize,
    state: Mutex<State>,
    cv: Condvar,
}

impl Shared {
    fn same_data(&self, data: &[u8]) -> bool {
        data.as_ptr() as usize == self.data_ptr && data.len() == self.data_len
    }

    fn lex(&self, data: &[u8], k: usize, chunk: Option<Box<Chunk>>) -> Slot {
        let (start, limit) = (self.starts[k] as usize, self.starts[k + 1] as usize);
        match std::panic::catch_unwind(core::panic::AssertUnwindSafe(|| lex_chunk(data, start, limit, chunk))) {
            Ok(c) => Slot::Done(c),
            Err(_) => Slot::Failed,
        }
    }

    /// Give a chunk the consumer is done with back to the workers.
    fn recycle(&self, chunk: Box<Chunk>) {
        let mut st = self.state.lock().unwrap();
        if st.pool.len() < self.window {
            st.pool.push(chunk);
        }
    }

    /// The chunk `k` for the consumer: taken when lexed, lexed here when no
    /// worker has started it, else waited for. `None` if it failed.
    fn take(&self, data: &[u8], k: usize) -> Option<Box<Chunk>> {
        let mut st = self.state.lock().unwrap();
        if st.consumer != k {
            st.consumer = k;
            self.cv.notify_all();
        }
        loop {
            match core::mem::replace(&mut st.slots[k], Slot::Taken) {
                Slot::Done(c) => return Some(c),
                Slot::Pending => {
                    st.slots[k] = Slot::Running;
                    let recycled = st.pool.pop();
                    drop(st);
                    return match self.lex(data, k, recycled) {
                        Slot::Done(c) => Some(c),
                        _ => None,
                    };
                }
                Slot::Running => {
                    st.slots[k] = Slot::Running;
                    st = self.cv.wait(st).unwrap();
                }
                Slot::Failed | Slot::Taken => return None,
            }
        }
    }

    fn cancel(&self) {
        let mut st = self.state.lock().unwrap();
        st.cancelled = true;
        self.cv.notify_all();
    }
}

/// Lexes a content stream on worker threads for a [`Consumer`] (see the
/// module documentation). Create it for the stream, run [`Self::work`] on
/// some threads, and interpret `TypedIter::parallel(data, &lexer)` on the
/// current one; [`Self::cancel`] (or dropping the iterator) ends the work.
pub struct ParallelLexer {
    shared: Arc<Shared>,
}

impl ParallelLexer {
    /// Whether `data` is large enough for parallel lexing to pay off.
    pub fn worthwhile(data: &[u8]) -> bool {
        data.len() >= 8 * CHUNK && data.len() < u32::MAX as usize
    }

    /// Prepare the lexing of `data` for at most `workers` threads.
    pub fn new(data: &[u8], workers: usize) -> Self {
        Self::with_chunk_size(data, workers, CHUNK)
    }

    pub(crate) fn with_chunk_size(data: &[u8], workers: usize, chunk: usize) -> Self {
        let len = data.len().min(u32::MAX as usize - 1);
        let mut starts = vec![0u32];
        let mut pos = chunk;
        while pos < len {
            // Just after a line break, where an instruction most likely
            // starts (any offset is correct, see above).
            let search = &data[pos..len.min(pos + 4096)];
            let s = search.iter().position(|&b| b == b'\n' || b == b'\r').map_or(pos, |i| pos + i + 1);
            if s >= len {
                break;
            }
            if s > *starts.last().unwrap() as usize {
                starts.push(s as u32);
            }
            pos = s + chunk;
        }
        let n = starts.len();
        starts.push(len as u32);
        let mut slots = Vec::with_capacity(n);
        slots.resize_with(n, || Slot::Pending);
        Self {
            shared: Arc::new(Shared {
                data_ptr: data.as_ptr() as usize,
                data_len: data.len(),
                starts,
                window: 2 * workers.max(1) + 2,
                state: Mutex::new(State { slots, next_claim: 0, consumer: 0, cancelled: false, pool: Vec::new() }),
                cv: Condvar::new(),
            }),
        }
    }

    /// Lex chunks (ahead of the consumer, within a window) until all are
    /// lexed or the work is cancelled. `data` must be the stream this lexer
    /// was made for (otherwise this does nothing).
    pub fn work(&self, data: &[u8]) {
        let sh = &*self.shared;
        if !sh.same_data(data) {
            return;
        }
        let mut st = sh.state.lock().unwrap();
        loop {
            if st.cancelled || st.next_claim >= st.slots.len() {
                return;
            }
            let k = st.next_claim;
            if k >= st.consumer + sh.window {
                st = sh.cv.wait(st).unwrap();
                continue;
            }
            st.next_claim += 1;
            if !matches!(st.slots[k], Slot::Pending) {
                continue;
            }
            st.slots[k] = Slot::Running;
            let recycled = st.pool.pop();
            drop(st);
            let slot = sh.lex(data, k, recycled);
            st = sh.state.lock().unwrap();
            st.slots[k] = slot;
            sh.cv.notify_all();
        }
    }

    /// Stop the workers.
    pub fn cancel(&self) {
        self.shared.cancel();
    }

    pub(crate) fn consumer(&self, data: &[u8]) -> Option<Consumer> {
        if !self.shared.same_data(data) || self.shared.starts.len() < 2 {
            return None;
        }
        Some(Consumer { shared: self.shared.clone(), mode: Mode::Start, handed_out: 0 })
    }
}

enum Mode {
    /// Nothing taken yet.
    Start,
    /// Handing out instruction `j` of chunk `k` next.
    Chunk { k: usize, chunk: Box<Chunk>, j: usize },
    /// Lexing sequentially until an instruction ends where an instruction
    /// of chunk `k` (or a later one) starts.
    Resync { k: usize, chunk: Option<Box<Chunk>> },
    /// Past the last chunk.
    Done,
}

/// What the iterator does next.
pub(crate) enum Step {
    /// The instruction with operator `OPERATORS[op]` and the numbers
    /// [`Consumer::numbers`]`(start, len)` (the reader is after it).
    Numbers { op: u8, start: u32, len: u8 },
    /// Read the next instruction with the sequential lexer.
    Read,
}

/// The consuming side, kept by `UntypedIter`.
pub(crate) struct Consumer {
    shared: Arc<Shared>,
    mode: Mode,
    /// Instructions handed out from chunks (for tests).
    handed_out: usize,
}

impl core::fmt::Debug for Consumer {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("Consumer")
    }
}

impl Drop for Consumer {
    fn drop(&mut self) {
        self.shared.cancel();
    }
}

impl Consumer {
    /// The next instruction at the reader's offset (an instruction
    /// boundary of the sequential lexer).
    pub(crate) fn next(&mut self, r: &mut Reader<'_>) -> Step {
        let offset = r.offset() as u32;
        let data = r.data;
        loop {
            match &mut self.mode {
                Mode::Start => self.enter(data, offset, 0),
                Mode::Chunk { chunk, j, .. } if *j < chunk.ops.len() => {
                    debug_assert_eq!(chunk.boundary(*j), offset);
                    let op = chunk.ops[*j];
                    *j += 1;
                    if op.op == READ {
                        return Step::Read;
                    }
                    r.jump(op.end as usize);
                    self.handed_out += 1;
                    return Step::Numbers { op: op.op, start: op.num_start, len: op.num_len };
                }
                Mode::Chunk { k, .. } => {
                    // Exhausted (or stopped): continue in the next chunk.
                    let k = *k + 1;
                    if let Mode::Chunk { chunk, .. } = core::mem::replace(&mut self.mode, Mode::Done) {
                        self.shared.recycle(chunk);
                    }
                    self.enter(data, offset, k);
                }
                Mode::Resync { .. } => {
                    self.resync(data, offset);
                    if matches!(self.mode, Mode::Resync { .. } | Mode::Done) {
                        return Step::Read;
                    }
                }
                Mode::Done => return Step::Read,
            }
        }
    }

    /// The numbers of the instruction [`Self::next`] just returned.
    #[inline]
    pub(crate) fn numbers(&self, start: u32, len: u8) -> &[Number] {
        match &self.mode {
            Mode::Chunk { chunk, .. } => &chunk.nums[start as usize..][..len as usize],
            _ => &[],
        }
    }

    /// Continue at `offset` with chunk `k` or a later one.
    fn enter(&mut self, data: &[u8], offset: u32, k: usize) {
        let n = self.shared.starts.len() - 1;
        if k >= n {
            self.mode = Mode::Done;
            return;
        }
        let chunk = self.shared.take(data, k);
        self.mode = Mode::Resync { k, chunk };
        self.resync(data, offset);
    }

    /// In `Resync` mode: switch to the chunk if `offset` starts one of its
    /// instructions; move on to later chunks once `offset` is past it.
    fn resync(&mut self, data: &[u8], offset: u32) {
        let n = self.shared.starts.len() - 1;
        loop {
            let Mode::Resync { k, chunk } = &mut self.mode else { return };
            let k = *k;
            let past = match chunk {
                Some(c) => offset > c.last_boundary(),
                None => offset >= self.shared.starts[k + 1],
            };
            if past {
                if let Some(c) = chunk.take() {
                    self.shared.recycle(c);
                }
                if k + 1 >= n {
                    self.mode = Mode::Done;
                    return;
                }
                let next = self.shared.take(data, k + 1);
                self.mode = Mode::Resync { k: k + 1, chunk: next };
                continue;
            }
            if let Some(c) = chunk
                && let Some(j) = c.find(offset)
            {
                let chunk = chunk.take().unwrap();
                self.mode = Mode::Chunk { k, chunk, j };
            }
            return;
        }
    }
}

#[cfg(test)]
mod pdfrust_tests {
    use super::*;
    use crate::content::fast::OPERATORS;
    use crate::content::UntypedIter;
    use alloc::format;
    use alloc::string::String;

    /// Every instruction (operator and operands), and what the iterator
    /// yields after it first returned `None` (a few more calls).
    fn collect(mut iter: UntypedIter<'_>) -> Vec<String> {
        let mut out = Vec::new();
        let mut nones = 0;
        while nones < 3 {
            match iter.next() {
                Some(i) => out.push(format!("{:?} {:?}", i.operator, i.operands)),
                None => {
                    out.push(String::from("<none>"));
                    nones += 1;
                }
            }
        }
        out
    }

    fn parallel(data: &[u8], chunk: usize, workers: usize) -> Vec<String> {
        let lexer = ParallelLexer::with_chunk_size(data, workers, chunk);
        std::thread::scope(|s| {
            for _ in 0..workers {
                s.spawn(|| lexer.work(data));
            }
            let out = collect(UntypedIter::parallel(data, &lexer));
            lexer.cancel();
            out
        })
    }

    fn check(data: &[u8]) {
        let want = collect(UntypedIter::new(data));
        for chunk in [1, 2, 3, 5, 7, 11, 16, 23, 40, 64, 100, 257, 1000] {
            for workers in [0, 1, 3] {
                assert_eq!(parallel(data, chunk, workers), want, "chunk {chunk}, {workers} workers");
            }
        }
    }

    const TRICKY: &[u8] = b"q 1 0 0 -1 0 200 cm\n0 1.0 0 rg\n0 0 m 200 0 l\n200 200 l h f\n\
(a string\nwith (nested) parens \\) and\n 1 2 m\n lines) Tj\n\
[(ar\nray) -250 (of) 3.5 (str\\(ings)] TJ\n%a comment 1 2 3 re f\n%another\r\n\
/GS1 gs /Name#20with#20escapes 7 Tf <414243> Tj <<\n/MCID 3 /K [1 2\n 3]\n>> BDC EMC\n\
1.2.3 4 m -.5 +.25 - l 12x 5 6 l 7 8 l\nBI /W 4 /H 1 /BPC 8 /CS /G ID \x00\n\x01EI\nEI q\x7f\x80\n1 2 l EI Q\n\
3 4 m 5 6 l S BT /F1 12 Tf 10 20 Td (Hello\n World) Tj ET\n\
0.1 0.2 0.3 0.4 re W n 1 g 1 1 1 RG\n";

    #[test]
    fn same_instructions_as_sequential() {
        check(TRICKY);
        // Many copies: chunks that start inside strings, comments, inline
        // images and dictionaries.
        let big: Vec<u8> = TRICKY.repeat(40);
        check(&big);
        // An operand stack overflow stops the iterator (and later calls
        // continue after it).
        let mut overflow = Vec::new();
        overflow.extend_from_slice(b"1 2 m 3 4 l\n");
        for i in 0..40 {
            overflow.extend_from_slice(format!("{i} ").as_bytes());
        }
        overflow.extend_from_slice(b"re\n5 6 l S\n");
        check(&overflow);
        check(b"");
        check(b"   \n  ");
        check(b"1 2 m\n(unterminated 3 4 l");
        check(b"1 2 m\n<< /A (x)");
    }

    #[test]
    fn same_instructions_on_random_streams() {
        const TOKENS: &[&[u8]] = &[
            b"1", b"-2.5", b".75", b"+3", b"10.", b"m", b"l", b"c", b"re", b"f", b"S", b"q", b"Q", b"cm", b"(",
            b")", b"\\", b"[", b"]", b"<", b">", b"<<", b">>", b"/N", b"%", b"\n", b"\r", b" ", b" ", b"BI",
            b"ID", b"EI", b"\x80", b"#", b"Tj", b"TJ", b"BT", b"ET", b"gs", b"x9", b"{", b"}",
        ];
        let mut seed = 0x2545_f491_4f6c_dd1du64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for _ in 0..300 {
            let n = (rand() % 400) as usize;
            let mut data = Vec::new();
            for _ in 0..n {
                data.extend_from_slice(TOKENS[(rand() % TOKENS.len() as u64) as usize]);
                if rand() % 3 == 0 {
                    data.push(b' ');
                }
            }
            let want = collect(UntypedIter::new(&data));
            for chunk in [1, 3, 8, 30] {
                assert_eq!(parallel(&data, chunk, 2), want, "chunk {chunk}: {:?}", String::from_utf8_lossy(&data));
            }
            check_typed(&data, &[2, 9]);
            crate::content::fast::pdfrust_tests::check_fast(&data);
        }
    }

    /// Typed instructions (what the interpreter sees), sequential and
    /// through the workers, including after the first `None`.
    fn collect_typed(mut iter: crate::content::TypedIter<'_>) -> Vec<String> {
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

    fn check_typed(data: &[u8], chunks: &[usize]) {
        use crate::content::TypedIter;
        // The sequential iterator without the fast path (`fast` checks
        // that one against the fast path).
        let mut seq = TypedIter::new(data);
        seq.untyped.fast = false;
        let want = collect_typed(seq);
        for &chunk in chunks {
            for workers in [0, 2] {
                let lexer = ParallelLexer::with_chunk_size(data, workers, chunk);
                let got = std::thread::scope(|s| {
                    for _ in 0..workers {
                        s.spawn(|| lexer.work(data));
                    }
                    let out = collect_typed(TypedIter::parallel(data, &lexer));
                    lexer.cancel();
                    out
                });
                assert_eq!(got, want, "chunk {chunk}, {workers} workers");
            }
        }
    }

    #[test]
    fn same_typed_instructions_as_sequential() {
        check_typed(TRICKY, &[1, 2, 5, 16, 64, 1000]);
        check_typed(&TRICKY.repeat(20), &[3, 40, 257]);
        // Every operator with 0 to 8 numbers (too few for some: those stop
        // the iterator or become `Fallback`), and garbage around them.
        let mut data = Vec::new();
        for (i, op) in OPERATORS.iter().enumerate() {
            for n in 0..9 {
                data.extend_from_slice(b"q ");
                for k in 0..n {
                    data.extend_from_slice(format!("{}{} ", if (i + k) % 3 == 0 { "-" } else { "" }, (i * 7 + k * 13) as f64 / 4.0).as_bytes());
                }
                data.extend_from_slice(op);
                data.extend_from_slice(b"
");
            }
        }
        data.extend_from_slice(b"1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 sc 1 g
");
        check_typed(&data, &[4, 50, 300]);
        // The path operators with too few operands stop the iterator: one
        // stream per operator so that each case is reached.
        for op in [&b"m"[..], b"l", b"c", b"v", b"y", b"re", b"h"] {
            for n in 0..7 {
                let mut d = Vec::new();
                d.extend_from_slice(b"0 0 m ");
                for k in 0..n {
                    d.extend_from_slice(format!("{k}.5 ").as_bytes());
                }
                d.extend_from_slice(op);
                d.extend_from_slice(b"
1 1 l
");
                check_typed(&d, &[1, 4]);
            }
        }
    }

    #[test]
    fn instructions_are_handed_out_by_chunks() {
        // On a plain stream nearly every instruction comes from a worker.
        let data: Vec<u8> = (0..5000).flat_map(|i| format!("{i} {}.5 m {i} 1 l S\n", i * 2).into_bytes()).collect();
        let lexer = ParallelLexer::with_chunk_size(&data, 1, 1000);
        let mut iter = UntypedIter::parallel(&data, &lexer);
        let mut n = 0;
        while iter.next().is_some() {
            n += 1;
        }
        assert_eq!(n, 15000);
        let handed_out = iter.parallel.as_ref().unwrap().handed_out;
        assert!(handed_out >= 14900, "{handed_out}");
    }
}
