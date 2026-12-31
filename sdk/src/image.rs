//! Pictures for the display: camera frames (NV12) scaled to it, and a small version of a JPEG
//! photo. A photo is decoded at 1/8, 1/4 or 1/2 of its size straight from the file's
//! frequencies, so that also a slow phone shows one with millions of pixels soon.

/// Pixels as 0x00RRGGBB, row by row.
#[derive(Clone, Debug, Default)]
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub px: Vec<u32>,
}

/// Full range YCbCr, as in JPEG
struct Colours {
    rv: [i32; 256],
    gu: [i32; 256],
    gv: [i32; 256],
    bu: [i32; 256],
}

impl Colours {
    fn new() -> Colours {
        let t = |f: f32| std::array::from_fn(|i| ((i as f32 - 128.0) * f).round() as i32);
        Colours { rv: t(1.402), gu: t(-0.344), gv: t(-0.714), bu: t(1.772) }
    }

    #[inline]
    fn rgb(&self, y: i32, u: u8, v: u8) -> u32 {
        let (u, v) = (u as usize, v as usize);
        let c = |x: i32| x.clamp(0, 255) as u32;
        c(y + self.rv[v]) << 16 | c(y + self.gu[u] + self.gv[v]) << 8 | c(y + self.bu[u])
    }
}

/// Scales camera frames of one size to another, and turns them if the camera sits sideways.
pub struct Scaler {
    from: (usize, usize),
    to: (usize, usize),
    /// for each output column and row: where its pixels are in the frame
    cols: Vec<Along>,
    rows: Vec<Along>,
    colours: Colours,
}

/// Offsets into the frame in one direction: the pixel, the next one, how far (of 16) that one
/// counts, and the colours'.
#[derive(Clone, Copy)]
struct Along {
    near: u32,
    next: u32,
    part: i32,
    colour: u32,
}

/// `step`: from one pixel to the next one; `backwards`: beginning at the other end.
fn along(from: usize, to: usize, step: usize, colour_step: usize, backwards: bool) -> Vec<Along> {
    let one = |i: usize| {
        let i = if backwards { to - 1 - i } else { i };
        // pixel centres, in 1/16 pixels
        let p = (((2 * i + 1) * from * 16) / (2 * to)).saturating_sub(8).min((from - 1) * 16);
        let (at, part) = (p / 16, (p % 16) as i32);
        let next = (at + 1).min(from - 1);
        Along { near: (at * step) as u32, next: (next * step) as u32, part, colour: (at / 2 * colour_step) as u32 }
    };
    (0..to).map(one).collect()
}

impl Scaler {
    /// `to` is the size after turning. `turned`: a quarter turn clockwise.
    pub fn new(from: (usize, usize), to: (usize, usize), turned: bool) -> Scaler {
        let (w, h) = from;
        let (cols, rows) = if turned {
            (along(h, to.0, w, w, true), along(w, to.1, 1, 2, false))
        } else {
            (along(w, to.0, 1, 2, false), along(h, to.1, w, w, false))
        };
        Scaler { from, to, cols, rows, colours: Colours::new() }
    }

    /// `nv12`: a frame, the rows of brightness and then half as many of U and V pairs. False
    /// if it is too short.
    pub fn nv12(&self, nv12: &[u8], out: &mut Image) -> bool {
        let ((fw, fh), (w, h)) = (self.from, self.to);
        if nv12.len() < fw * fh * 3 / 2 {
            return false;
        }
        let (luma, colour) = nv12.split_at(fw * fh);
        (out.w, out.h) = (w, h);
        out.px.resize(w * h, 0);
        for (line, r) in out.px.chunks_exact_mut(w).zip(&self.rows) {
            for (p, c) in line.iter_mut().zip(&self.cols) {
                let at = |a: u32, b: u32| luma[(a + b) as usize] as i32;
                let near = at(r.near, c.near) * (16 - c.part) + at(r.near, c.next) * c.part;
                let next = at(r.next, c.near) * (16 - c.part) + at(r.next, c.next) * c.part;
                let l = (near * (16 - r.part) + next * r.part + 128) >> 8;
                let uv = (r.colour + c.colour) as usize;
                *p = self.colours.rgb(l, colour[uv], colour[uv + 1]);
            }
        }
        true
    }
}

/// For each of `to` pixels made from `from`: the first one it is made of, and how much each
/// counts, in 1/1024. A Catmull-Rom filter, which keeps fine detail where an average blurs it.
fn weights(from: usize, to: usize) -> Vec<(usize, Vec<i32>)> {
    let step = from as f32 / to as f32;
    let wide = step.max(1.0);
    let filter = |x: f32| match x.abs() {
        x if x < 1.0 => (1.5 * x - 2.5) * x * x + 1.0,
        x if x < 2.0 => ((-0.5 * x + 2.5) * x - 4.0) * x + 2.0,
        _ => 0.0,
    };
    let one = |i: usize| {
        let centre = (i as f32 + 0.5) * step;
        let first = (centre - 2.0 * wide).max(0.0) as usize;
        let last = ((centre + 2.0 * wide).ceil() as usize).min(from);
        let w: Vec<f32> = (first..last).map(|j| filter((j as f32 + 0.5 - centre) / wide)).collect();
        let sum: f32 = w.iter().sum();
        let mut w: Vec<i32> = w.iter().map(|w| (w / sum * 1024.0).round() as i32).collect();
        // exactly 1024, so that a plain area stays as it is
        let missing = 1024 - w.iter().sum::<i32>();
        let middle = ((centre as usize).min(from - 1)) - first;
        w[middle] += missing;
        (first, w)
    };
    (0..to).map(one).collect()
}

impl Image {
    /// A quarter turn clockwise.
    pub fn turned(&self) -> Image {
        let (w, h) = (self.h, self.w);
        let px = (0..w * h).map(|i| self.px[(w - 1 - i % w) * self.w + i / w]).collect();
        Image { w, h, px }
    }

    /// As large as fits into `w` x `h`, in the middle of black, after `turns` quarter turns
    /// clockwise.
    pub fn fitted(&self, w: usize, h: usize, turns: u8) -> Image {
        // the small picture is quicker to turn
        let (w, h) = if turns % 2 == 1 { (h, w) } else { (w, h) };
        (0..turns % 4).fold(self.scaled(w, h), |i, _| i.turned())
    }

    fn scaled(&self, w: usize, h: usize) -> Image {
        let mut out = Image { w, h, px: vec![0; w * h] };
        if self.w == 0 || self.h == 0 {
            return out;
        }
        let (tw, th) =
            if self.w * h > self.h * w { (w, (self.h * w / self.w).max(1)) } else { ((self.w * h / self.h).max(1), h) };
        let (x0, y0) = ((w - tw) / 2, (h - th) / 2);
        let (cols, rows) = (weights(self.w, tw), weights(self.h, th));
        // first the rows' width, then the height
        let split = |p: u32| [(p >> 16 & 255) as i32, (p >> 8 & 255) as i32, (p & 255) as i32];
        let mut narrow: Vec<[i32; 3]> = Vec::with_capacity(tw * self.h);
        for line in self.px.chunks_exact(self.w) {
            narrow.extend(cols.iter().map(|(first, weights)| {
                let mut sum = [0; 3];
                for (&p, k) in line[*first..].iter().zip(weights) {
                    let c = split(p);
                    sum = [sum[0] + c[0] * k, sum[1] + c[1] * k, sum[2] + c[2] * k];
                }
                sum.map(|s| s >> 4) // 1/64 steps are enough in between
            }));
        }
        for (y, (first, weights)) in rows.iter().enumerate() {
            let mut sums = vec![[0i32; 3]; tw];
            for (line, k) in narrow[first * tw..].chunks_exact(tw).zip(weights) {
                for (s, c) in sums.iter_mut().zip(line) {
                    *s = [s[0] + c[0] * k, s[1] + c[1] * k, s[2] + c[2] * k];
                }
            }
            for (p, s) in out.px[(y0 + y) * w + x0..].iter_mut().zip(sums) {
                let c = s.map(|v| ((v + (1 << 15)) >> 16).clamp(0, 255) as u32);
                *p = c[0] << 16 | c[1] << 8 | c[2];
            }
        }
        out
    }
}

/// The start of a JPEG file with a note of when it was taken ("2026:12:31 19:05:12") and how
/// many quarter turns clockwise bring it upright, which most programs that show photos do.
/// To be put in the place of the first two bytes.
pub fn exif(time: &str, turns: u8) -> Vec<u8> {
    let orientation = [1u8, 6, 3, 8][turns as usize % 4];
    let mut t = b"II*\0\x08\0\0\0\x02\0".to_vec();
    t.extend([0x12, 0x01, 3, 0, 1, 0, 0, 0, orientation, 0, 0, 0]);
    t.extend([0x32, 0x01, 2, 0, 20, 0, 0, 0, 38, 0, 0, 0]);
    t.extend([0; 4]); // no further directory
    t.extend(time.bytes().chain(std::iter::repeat(0)).take(20));
    let mut out = vec![0xff, 0xd8, 0xff, 0xe1];
    out.extend(((t.len() + 8) as u16).to_be_bytes());
    out.extend(b"Exif\0\0");
    out.extend(t);
    out
}

/// Quarter turns clockwise that bring a photo upright, as noted in the file.
pub fn turns(data: &[u8]) -> u8 {
    let find = || {
        let mut at = 2;
        while data.get(at)? == &0xff && *data.get(at + 1)? != 0xda {
            let len = u16::from_be_bytes([*data.get(at + 2)?, *data.get(at + 3)?]) as usize;
            let seg = data.get(at + 4..at + 2 + len)?;
            if let Some(t) = seg.strip_prefix(b"Exif\0\0") {
                let little = t.starts_with(b"II");
                let word = |at: usize| {
                    let b = [*t.get(at)?, *t.get(at + 1)?];
                    Some(if little { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) } as usize)
                };
                let dir = if little { word(4)? } else { word(6)? };
                return (0..word(dir)?).find(|i| word(dir + 2 + 12 * i) == Some(0x112)).and_then(|i| word(dir + 10 + 12 * i));
            }
            at += 2 + len;
        }
        None
    };
    match find() {
        Some(6) => 1,
        Some(3) => 2,
        Some(8) => 3,
        _ => 0,
    }
}

const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28,
    35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55,
    62, 63,
];

/// Codes up to this many bits are looked up at once
const FAST: u32 = 9;

struct Huffman {
    /// by the next 9 bits: length << 8 | value, 0 for longer codes
    fast: Vec<u16>,
    /// for each length: the first code after it (shifted to 16 bits), and value index - code
    end: [u32; 18],
    delta: [i32; 17],
    values: Vec<u8>,
}

impl Huffman {
    fn new(counts: &[u8], values: &[u8]) -> Option<Huffman> {
        let mut h = Huffman { fast: vec![0; 1 << FAST], end: [0; 18], delta: [0; 17], values: values.to_vec() };
        let (mut code, mut k) = (0u32, 0usize);
        for len in 1..=16u32 {
            let n = counts[len as usize - 1] as usize;
            h.delta[len as usize] = k as i32 - code as i32;
            for _ in 0..n {
                if code >= 1 << len {
                    return None;
                }
                if len <= FAST {
                    let at = (code << (FAST - len)) as usize;
                    h.fast[at..at + (1 << (FAST - len))].fill((len as u16) << 8 | values[k] as u16);
                }
                code += 1;
                k += 1;
            }
            h.end[len as usize] = code << (16 - len);
            code <<= 1;
        }
        h.end[17] = u32::MAX;
        Some(h)
    }
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
    acc: u32,
    n: u32,
}

impl Bits<'_> {
    /// At least 16 bits; zeros once a marker or the end is reached
    #[inline]
    fn fill(&mut self) {
        while self.n <= 24 {
            let b = match self.data.get(self.at) {
                Some(0xff) if self.data.get(self.at + 1) == Some(&0) => {
                    self.at += 2;
                    0xff
                }
                Some(0xff) | None => 0,
                Some(&b) => {
                    self.at += 1;
                    b
                }
            };
            self.acc |= (b as u32) << (24 - self.n);
            self.n += 8;
        }
    }

    #[inline]
    fn skip(&mut self, n: u32) {
        self.acc <<= n;
        self.n -= n;
    }

    #[inline]
    fn code(&mut self, h: &Huffman) -> Option<u8> {
        self.fill();
        let f = h.fast[(self.acc >> (32 - FAST)) as usize];
        if f != 0 {
            self.skip(f as u32 >> 8);
            return Some(f as u8);
        }
        let top = self.acc >> 16;
        let len = (FAST as usize + 1..=16).find(|&l| top < h.end[l])?;
        let at = (top >> (16 - len)) as i32 + h.delta[len];
        self.skip(len as u32);
        h.values.get(at as usize).copied()
    }

    /// The signed value of `n` bits
    #[inline]
    fn value(&mut self, n: u32) -> i32 {
        if n == 0 {
            return 0;
        }
        self.fill();
        let v = (self.acc >> (32 - n)) as i32;
        self.skip(n);
        if v < 1 << (n - 1) {
            v - (1 << n) + 1
        } else {
            v
        }
    }

    /// Go behind the next restart marker
    fn restart(&mut self) {
        (self.acc, self.n) = (0, 0);
        while self.at + 1 < self.data.len() {
            if self.data[self.at] == 0xff && (0xd0..=0xd7).contains(&self.data[self.at + 1]) {
                self.at += 2;
                return;
            }
            if self.data[self.at] == 0xff && self.data[self.at + 1] == 0xd9 {
                return;
            }
            self.at += 1;
        }
    }
}

#[derive(Default)]
struct Component {
    id: u8,
    h: usize,
    v: usize,
    quant: usize,
    dc: usize,
    ac: usize,
    last: i32,
    stride: usize,
    plane: Vec<u8>,
}

/// A photo at 1/8, 1/4, 1/2 or all of its size: the smallest that is still at least `width`
/// wide. Only what cameras write: baseline JPEG, grey or YCbCr. None for anything else.
pub fn jpeg(data: &[u8], width: usize) -> Option<Image> {
    let word = |at: usize| Some((*data.get(at)? as usize) << 8 | *data.get(at + 1)? as usize);
    if word(0)? != 0xffd8 {
        return None;
    }
    let mut quants = [[0i32; 64]; 4];
    let (mut dcs, mut acs): ([Option<Huffman>; 4], [Option<Huffman>; 4]) = Default::default();
    let mut comps: Vec<Component> = Vec::new();
    let (mut w, mut h, mut interval) = (0, 0, 0);
    let mut at = 2;
    loop {
        if *data.get(at)? != 0xff {
            return None;
        }
        let marker = *data.get(at + 1)?;
        if marker == 0xff {
            at += 1;
            continue;
        }
        let len = word(at + 2)?;
        let seg = data.get(at + 4..at + 2 + len)?;
        at += 2 + len;
        match marker {
            0xdb => {
                let mut s = seg;
                while let [pq, rest @ ..] = s {
                    let size = if pq >> 4 == 0 { 64 } else { 128 };
                    let (t, table) = (quants.get_mut((pq & 15) as usize)?, rest.get(..size)?);
                    for i in 0..64 {
                        t[i] = if size == 64 { table[i] as i32 } else { (table[2 * i] as i32) << 8 | table[2 * i + 1] as i32 };
                    }
                    s = &rest[size..];
                }
            }
            0xc4 => {
                let mut s = seg;
                while !s.is_empty() {
                    let counts = s.get(1..17)?;
                    let n: usize = counts.iter().map(|&c| c as usize).sum();
                    let table = Huffman::new(counts, s.get(17..17 + n)?)?;
                    let set = if s[0] >> 4 == 0 { &mut dcs } else { &mut acs };
                    *set.get_mut((s[0] & 15) as usize)? = Some(table);
                    s = &s[17 + n..];
                }
            }
            0xc0 | 0xc1 => {
                if seg.len() < 6 || seg[0] != 8 || seg.len() < 6 + 3 * seg[5] as usize {
                    return None;
                }
                h = (seg[1] as usize) << 8 | seg[2] as usize;
                w = (seg[3] as usize) << 8 | seg[4] as usize;
                comps = seg[6..]
                    .chunks_exact(3)
                    .take(seg[5] as usize)
                    .map(|c| Component { id: c[0], h: (c[1] >> 4) as usize, v: (c[1] & 15) as usize, quant: c[2] as usize, ..Default::default() })
                    .collect();
                let good = |c: &Component| (1..=2).contains(&c.h) && (1..=2).contains(&c.v) && c.quant < 4;
                if w == 0 || h == 0 || w * h > 40_000_000 || !matches!(comps.len(), 1 | 3) || !comps.iter().all(good) {
                    return None;
                }
            }
            0xc2..=0xcf => return None, // progressive and others
            0xdd => interval = (*seg.first()? as usize) << 8 | *seg.get(1)? as usize,
            0xda => {
                // all components in one scan
                if comps.is_empty() || *seg.first()? as usize != comps.len() || seg.len() < 1 + 2 * comps.len() {
                    return None;
                }
                for (c, s) in comps.iter_mut().zip(seg[1..].chunks_exact(2)) {
                    (c.dc, c.ac) = ((s[1] >> 4) as usize & 3, s[1] as usize & 3);
                    if s[0] != c.id || dcs[c.dc].is_none() || acs[c.ac].is_none() {
                        return None;
                    }
                }
                break;
            }
            _ => {}
        }
    }

    if comps.len() == 1 {
        (comps[0].h, comps[0].v) = (1, 1);
    }
    let (hmax, vmax) = comps.iter().fold((1, 1), |m, c| (m.0.max(c.h), m.1.max(c.v)));
    // blocks become n x n pixels
    let n = [1usize, 2, 4].into_iter().find(|n| w * n / 8 >= width).unwrap_or(8);
    let (across, down) = (w.div_ceil(8 * hmax), h.div_ceil(8 * vmax));
    for c in &mut comps {
        c.stride = across * c.h * n;
        c.plane = vec![0; c.stride * down * c.v * n];
    }
    // the cosines for n pixels from the lowest n of 8 frequencies, 12 bits
    let mut basis = [[0i32; 8]; 8];
    for (x, row) in basis.iter_mut().enumerate().take(n) {
        for (k, b) in row.iter_mut().enumerate().take(n) {
            let c = if k == 0 { (0.125f32).sqrt() } else { 0.5 };
            let angle = (2 * x + 1) as f32 * k as f32 * std::f32::consts::PI / (2 * n) as f32;
            *b = (c * angle.cos() * 4096.0).round() as i32;
        }
    }

    let mut bits = Bits { data, at, acc: 0, n: 0 };
    for mcu in 0..across * down {
        if interval > 0 && mcu > 0 && mcu % interval == 0 {
            bits.restart();
            comps.iter_mut().for_each(|c| c.last = 0);
        }
        let (mx, my) = (mcu % across, mcu / across);
        for c in &mut comps {
            let (dc, ac, quant) = (dcs[c.dc].as_ref()?, acs[c.ac].as_ref()?, &quants[c.quant]);
            for block in 0..c.h * c.v {
                let mut f = [0i32; 64];
                let len = bits.code(dc)? as u32;
                if len > 15 {
                    return None;
                }
                c.last = c.last.wrapping_add(bits.value(len));
                f[0] = c.last.wrapping_mul(quant[0]);
                let mut flat = true;
                let mut k = 1;
                while k < 64 {
                    let rs = bits.code(ac)?;
                    let (run, len) = ((rs >> 4) as usize, (rs & 15) as u32);
                    if len == 0 {
                        if run != 15 {
                            break;
                        }
                        k += 16;
                        continue;
                    }
                    k += run;
                    if k > 63 {
                        return None;
                    }
                    let v = bits.value(len);
                    let z = ZIGZAG[k] as usize;
                    if z / 8 < n && z % 8 < n {
                        f[z] = v.wrapping_mul(quant[k]);
                        flat = false;
                    }
                    k += 1;
                }
                let x0 = (mx * c.h + block % c.h) * n;
                let y0 = (my * c.v + block / c.h) * n;
                if flat {
                    let v = ((f[0].clamp(-32768, 32767) + 4) / 8 + 128).clamp(0, 255) as u8;
                    for y in y0..y0 + n {
                        c.plane[y * c.stride + x0..][..n].fill(v);
                    }
                    continue;
                }
                if n == 2 {
                    // the cosines are all the same: only sums and differences
                    let (a, b) = (f[0].wrapping_add(f[8]), f[0].wrapping_sub(f[8]));
                    let (e, d) = (f[1].wrapping_add(f[9]), f[1].wrapping_sub(f[9]));
                    let p = |v: i32| ((v.wrapping_add(4) >> 3).clamp(-128, 127) + 128) as u8;
                    let at = y0 * c.stride + x0;
                    c.plane[at..at + 2].copy_from_slice(&[p(a.wrapping_add(e)), p(a.wrapping_sub(e))]);
                    c.plane[at + c.stride..at + c.stride + 2].copy_from_slice(&[p(b.wrapping_add(d)), p(b.wrapping_sub(d))]);
                    continue;
                }
                // columns, then rows
                let mut t = [0i64; 64];
                for x in 0..n {
                    for y in 0..n {
                        t[y * 8 + x] = (0..n).map(|k| basis[y][k] as i64 * f[k * 8 + x] as i64).sum();
                    }
                }
                for y in 0..n {
                    let line = &mut c.plane[(y0 + y) * c.stride + x0..][..n];
                    for (x, p) in line.iter_mut().enumerate() {
                        let v: i64 = (0..n).map(|k| basis[x][k] as i64 * t[y * 8 + k]).sum();
                        *p = (((v + (1 << 23)) >> 24) + 128).clamp(0, 255) as u8;
                    }
                }
            }
        }
    }

    let (ow, oh) = ((w * n / 8).max(1), (h * n / 8).max(1));
    let mut px = Vec::with_capacity(ow * oh);
    let colours = Colours::new();
    for y in 0..oh {
        // a component has as many pixels as the largest, or half
        let line = |i: usize| {
            let c = &comps[i];
            (&c.plane[(y >> (c.v < vmax) as u32) * c.stride..][..c.stride], (c.h < hmax) as u32)
        };
        let (l, ls) = line(0);
        match comps.len() {
            3 => {
                let ((u, us), (v, vs)) = (line(1), line(2));
                px.extend((0..ow).map(|x| colours.rgb(l[x >> ls] as i32, u[x >> us], v[x >> vs])));
            }
            _ => px.extend(l[..ow].iter().map(|&l| l as u32 * 0x010101)),
        }
    }
    Some(Image { w: ow, h: oh, px })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 160x120: left half (200, 40, 40), right half (40, 60, 200), rows darker downwards; 4:2:0
    /// with a restart marker after each row of blocks
    const PHOTO: &[u8] = include_bytes!("../tests/halves.jpg");

    fn near(p: u32, r: i32, g: i32, b: i32) -> bool {
        let d = |shift: u32, v: i32| ((p >> shift & 255) as i32 - v).abs();
        d(16, r) < 12 && d(8, g) < 12 && d(0, b) < 12
    }

    #[test]
    fn photo_at_all_scales() {
        for (width, w, h) in [(20, 20, 15), (30, 40, 30), (80, 80, 60), (100, 160, 120)] {
            let i = jpeg(PHOTO, width).unwrap();
            assert_eq!((i.w, i.h, i.px.len()), (w, h, w * h));
            let at = |x: usize, y: usize| i.px[y * h / 120 * w + x * w / 160];
            for (y, f) in [(4, 1.0f32), (60, 0.75), (116, 0.5)] {
                let c = |v: f32| (v * f) as i32;
                assert!(near(at(40, y), c(200.0), c(40.0), c(40.0)), "{width}: {:06x}", at(40, y));
                assert!(near(at(120, y), c(40.0), c(60.0), c(200.0)), "{width}: {:06x}", at(120, y));
            }
        }
    }

    #[test]
    fn damaged_photos() {
        for n in 0..PHOTO.len() {
            jpeg(&PHOTO[..n], 20); // no panic
            let mut p = PHOTO.to_vec();
            p[n] ^= 0x55;
            jpeg(&p, 40);
        }
        assert!(jpeg(b"", 20).is_none());
    }

    #[test]
    fn frames() {
        // 4 brightness columns, colours neutral
        let mut f: Vec<u8> = (0..32 * 24).map(|i| (i % 32 / 8 * 60) as u8).collect();
        f.resize(32 * 24 * 3 / 2, 128);
        let mut out = Image::default();
        assert!(Scaler::new((32, 24), (24, 18), false).nv12(&f, &mut out));
        for y in 0..18 {
            assert_eq!([2, 9, 14, 21].map(|x| out.px[y * 24 + x] & 255), [0, 60, 120, 180]);
        }
        assert!(!Scaler::new((32, 24), (24, 18), false).nv12(&f[1..], &mut out));
    }

    #[test]
    fn turned_frames() {
        // turning first or scaling first is the same, but for rounding
        let mut f: Vec<u8> = (0..32 * 24).map(|i| (i % 32 * 5 + i / 32 * 3) as u8).collect();
        f.extend((0..12 * 32).map(|i| if i % 2 == 0 { (i % 32 * 6) as u8 } else { (i / 32 * 20) as u8 }));
        let (mut a, mut b) = (Image::default(), Image::default());
        assert!(Scaler::new((32, 24), (24, 18), false).nv12(&f, &mut a));
        assert!(Scaler::new((32, 24), (18, 24), true).nv12(&f, &mut b));
        let a = a.turned();
        assert_eq!((a.w, a.h, b.w, b.h), (18, 24, 18, 24));
        for (p, q) in a.px.iter().zip(&b.px) {
            for s in [0, 8, 16] {
                assert!((p >> s & 255).abs_diff(q >> s & 255) < 30, "{p:06x} {q:06x}");
            }
        }
        // the top left corner goes to the top right
        let i = Image { w: 3, h: 2, px: vec![1, 2, 3, 4, 5, 6] }.turned();
        assert_eq!((i.w, i.h, i.px), (2, 3, vec![4, 1, 5, 2, 6, 3]));
    }

    #[test]
    fn notes_in_photos() {
        for n in 0..4 {
            let mut p = exif("2026:12:31 19:05:12", n);
            p.extend(&PHOTO[2..]);
            assert_eq!(turns(&p), n);
            assert_eq!(jpeg(&p, 20).unwrap().px, jpeg(PHOTO, 20).unwrap().px);
            for end in 0..p.len() {
                turns(&p[..end]); // no panic
            }
        }
        assert_eq!(turns(PHOTO), 0);
    }

    #[test]
    fn fitting() {
        let i = Image { w: 4, h: 2, px: vec![0x102030; 8] };
        let o = i.fitted(20, 20, 0);
        assert_eq!(o.px.iter().filter(|&&p| p == 0x102030).count(), 200);
        assert_eq!((o.px[0], o.px[5 * 20], o.px[15 * 20 - 1]), (0, 0x102030, 0x102030));
        let big = Image { w: 100, h: 200, px: vec![7; 20000] }.fitted(24, 18, 2);
        assert_eq!(big.px.iter().filter(|&&p| p == 7).count(), 9 * 18);
    }
}
