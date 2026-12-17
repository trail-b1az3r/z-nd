//! A tiny x86-64 assembler: raw bytes, labels and relative jumps, and
//! absolute addresses filled in when the image is linked.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Label(usize);

/// Where an absolute address points.
#[derive(Clone, Copy, Debug)]
pub enum Abs {
    /// Offset into the data (string) section.
    Data(usize),
    /// Offset into the zeroed memory after the image.
    Bss(usize),
}

/// Condition codes (the low nibble of `jcc`/`setcc`).
pub mod cc {
    pub const O: u8 = 0x0;
    pub const B: u8 = 0x2;
    pub const E: u8 = 0x4;
    pub const NE: u8 = 0x5;
    pub const S: u8 = 0x8;
    pub const NS: u8 = 0x9;
    pub const L: u8 = 0xC;
    pub const GE: u8 = 0xD;
    pub const LE: u8 = 0xE;
    pub const G: u8 = 0xF;
}

#[derive(Default)]
pub struct Asm {
    pub code: Vec<u8>,
    labels: Vec<Option<usize>>,
    rel: Vec<(usize, Label)>,
    pub abs: Vec<(usize, Abs)>,
}

impl Asm {
    pub fn pos(&self) -> usize {
        self.code.len()
    }
    pub fn b(&mut self, bytes: &[u8]) {
        self.code.extend_from_slice(bytes);
    }
    pub fn i32(&mut self, v: i32) {
        self.b(&v.to_le_bytes());
    }
    pub fn label(&mut self) -> Label {
        self.labels.push(None);
        Label(self.labels.len() - 1)
    }
    pub fn bind(&mut self, l: Label) {
        self.labels[l.0] = Some(self.code.len());
    }
    fn rel32(&mut self, l: Label) {
        self.rel.push((self.code.len(), l));
        self.i32(0);
    }
    pub fn jmp(&mut self, l: Label) {
        self.b(&[0xE9]);
        self.rel32(l);
    }
    pub fn jcc(&mut self, c: u8, l: Label) {
        self.b(&[0x0F, 0x80 + c]);
        self.rel32(l);
    }
    pub fn call(&mut self, l: Label) {
        self.b(&[0xE8]);
        self.rel32(l);
    }
    /// `opcode` followed by a 64-bit absolute address.
    pub fn abs64(&mut self, opcode: &[u8], a: Abs) {
        self.b(opcode);
        self.abs.push((self.code.len(), a));
        self.b(&[0; 8]);
    }
    /// mov rax, imm
    pub fn mov_rax(&mut self, v: i64) {
        if let Ok(v32) = i32::try_from(v) {
            self.b(&[0x48, 0xC7, 0xC0]);
            self.i32(v32);
        } else {
            self.b(&[0x48, 0xB8]);
            self.b(&v.to_le_bytes());
        }
    }
    /// mov rsi, address
    pub fn rsi_addr(&mut self, a: Abs) {
        self.abs64(&[0x48, 0xBE], a);
    }
    /// mov rax, [rbp+disp] / mov [rbp+disp], rax
    pub fn load_rbp(&mut self, disp: i32) {
        self.b(&[0x48, 0x8B, 0x85]);
        self.i32(disp);
    }
    pub fn store_rbp(&mut self, disp: i32) {
        self.b(&[0x48, 0x89, 0x85]);
        self.i32(disp);
    }
    /// movabs rax, [addr] / movabs [addr], rax
    pub fn load_abs(&mut self, a: Abs) {
        self.abs64(&[0x48, 0xA1], a);
    }
    pub fn store_abs(&mut self, a: Abs) {
        self.abs64(&[0x48, 0xA3], a);
    }
    pub fn push_rax(&mut self) {
        self.b(&[0x50]);
    }
    pub fn pop_rax(&mut self) {
        self.b(&[0x58]);
    }
    pub fn pop_rcx(&mut self) {
        self.b(&[0x59]);
    }
    /// mov rcx, rax
    pub fn rcx_rax(&mut self) {
        self.b(&[0x48, 0x89, 0xC1]);
    }
    /// test rax, rax
    pub fn test_rax(&mut self) {
        self.b(&[0x48, 0x85, 0xC0]);
    }
    /// setcc al; movzx eax, al
    pub fn setcc(&mut self, c: u8) {
        self.b(&[0x0F, 0x90 + c, 0xC0, 0x0F, 0xB6, 0xC0]);
    }

    /// Resolve the jumps; `addr` turns an [`Abs`] into an address.
    pub fn link(mut self, addr: impl Fn(Abs) -> u64) -> Vec<u8> {
        for (at, l) in &self.rel {
            let target = self.labels[l.0].expect("unbound label") as i64;
            let d = (target - (*at as i64 + 4)) as i32;
            self.code[*at..at + 4].copy_from_slice(&d.to_le_bytes());
        }
        for (at, a) in &self.abs {
            self.code[*at..at + 8].copy_from_slice(&addr(*a).to_le_bytes());
        }
        self.code
    }
}
