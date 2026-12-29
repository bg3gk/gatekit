// Format references: https://github.com/eiz/pybg3/blob/9ebda24314822bf35580e74bb7917f666ae046c6/src/rans.h
// https://github.com/yretenai/Knit/blob/develop/Knit/Compression/GrannyBitKnitCompression.cs
struct Model {
    cdf: Vec<u32>,
    hist: Vec<u32>,
    count: u32,
}
impl Model {
    fn new(n: u32) -> Self {
        let end = n.min(264);
        Self {
            cdf: (0..=n)
                .map(|i| {
                    if i < end {
                        (32768 - n + end) * i / end
                    } else {
                        32768 - n + i
                    }
                })
                .collect(),
            hist: vec![1; n as usize],
            count: 0,
        }
    }
    fn symbol(&mut self, s: &mut Stream) -> usize {
        let code = s.a & 32767;
        let i = self.cdf.partition_point(|&x| x <= code) - 1;
        let val = (s.a >> 15) * (self.cdf[i + 1] - self.cdf[i]) + code - self.cdf[i];
        s.push(val);
        let free = 32768 - self.hist.len() as u32;
        self.hist[i] += free / 1024;
        self.count += 1;
        if self.count == 1024 {
            self.hist[i] += 1 + free % 1024;
            let mut sum = 0;
            for (bin, edge) in self.hist.iter_mut().zip(&mut self.cdf[1..]) {
                sum += *bin;
                *bin = 1;
                *edge = (*edge + sum) / 2;
            }
            self.count = 0;
        }
        i
    }
}
struct Stream<'a> {
    src: &'a [u8],
    a: u32,
    b: u32,
}
impl Stream<'_> {
    fn word(&mut self) -> u32 {
        let n = u16::from_le_bytes(self.src[..2].try_into().unwrap());
        self.src = &self.src[2..];
        n as u32
    }
    fn refill(&mut self, v: u32) -> u32 {
        if v < 65536 {
            (v << 16) | self.word()
        } else {
            v
        }
    }
    fn push(&mut self, v: u32) {
        self.a = self.b;
        self.b = self.refill(v);
    }
    fn bits(&mut self, n: usize) -> usize {
        let out = self.a & ((1 << n) - 1);
        self.push(self.a >> n);
        out as usize
    }
    fn start(&mut self) {
        let q = self.word() << 16 | self.word();
        let shift = q & 15;
        let rest = self.refill(q >> 4);
        self.a = self.refill(rest >> shift);
        self.b = (((rest & ((1 << shift) - 1)) | (1 << shift)) << 16) | self.word();
    }
}
pub fn decode(src: &[u8], size: usize) -> Vec<u8> {
    assert!(size <= 64 << 20);
    let mut s = Stream { src, a: 0, b: 0 };
    assert_eq!(s.word(), 0x75b1);
    let mut cmds = [(); 4].map(|_| Model::new(300));
    let mut refs = [(); 4].map(|_| Model::new(40));
    let mut ext = Model::new(21);
    let mut out = Vec::with_capacity(size);
    let mut delta = 1;
    let mut lru = [1usize; 8];
    while out.len() < size {
        let end = ((out.len() / 65536 + 1) * 65536).min(size);
        if s.src.starts_with(&[0, 0]) {
            s.word();
            let len = end - out.len();
            out.extend(&s.src[..len]);
            s.src = &s.src[len..];
            continue;
        }
        s.start();
        if out.is_empty() {
            out.push(s.bits(8) as u8);
        }
        while out.len() < end {
            let lane = out.len() % 4;
            let c = cmds[lane].symbol(&mut s);
            if c < 256 {
                out.push((c as u8).wrapping_add(out[out.len() - delta]));
                continue;
            }
            let n = if c < 288 {
                c - 254
            } else {
                32 + (1 << (c - 287)) + s.bits(c - 287)
            };
            let r = refs[lane].symbol(&mut s);
            if r < 8 {
                lru[..=r].rotate_right(1);
                delta = lru[0];
            } else {
                let k = ext.symbol(&mut s);
                let mut more = s.bits(k % 16);
                if k >= 16 {
                    more = more << 16 | s.word() as usize;
                }
                lru[7] = lru[6];
                lru[6] = ((1 << k) + more - 1) * 32 + r - 7;
                delta = lru[6];
            }
            assert!(out.len() + n <= size, "{} + {} vs {}", out.len(), n, end);
            for _ in 0..n {
                out.push(out[out.len() - delta]);
            }
        }
        assert_eq!((s.a, s.b), (65536, 65536));
    }
    out
}
