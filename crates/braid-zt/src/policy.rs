use super::*;
use ed25519_dalek::{Signature, VerifyingKey};
fn verify(pk: &[u8; 64], msg: &[u8], sig: &[u8]) -> Result<()> {
    let h = Sha512::digest(msg);
    ensure!(sig.len() == 96 && sig[64..] == h[..32], "invalid digest");
    VerifyingKey::from_bytes(pk[32..].try_into()?)?
        .verify_strict(&h[..32], &Signature::from_slice(&sig[..64])?)?;
    Ok(())
}
fn parse(data: &[u8]) -> Result<HashMap<&str, Vec<u8>>> {
    let mut d = HashMap::new();
    for line in data.split(|b| *b == 10).filter(|s| !s.is_empty()) {
        let eq = line
            .iter()
            .position(|b| *b == 61)
            .context("missing equals")?;
        let mut v = Vec::new();
        let mut it = line[eq + 1..].iter();
        while let Some(&b) = it.next() {
            v.push(if b == 92 {
                match it.next() {
                    Some(b'0') => 0,
                    Some(b'n') => 10,
                    Some(b'r') => 13,
                    Some(b'e') => 61,
                    Some(92) => 92,
                    _ => anyhow::bail!("invalid escape"),
                }
            } else {
                b
            });
        }
        ensure!(
            d.insert(std::str::from_utf8(&line[..eq])?, v).is_none(),
            "duplicate field"
        );
    }
    Ok(d)
}
fn word(data: &[u8]) -> u64 {
    u64::from_be_bytes(data[..8].try_into().unwrap())
}
pub struct Policy {
    pub net: u64,
    pub ctrl: Id,
    pub ip: Ipv4Addr,
    pub com: Vec<u8>,
    pub coo: Vec<u8>,
    pub key: Key,
    pub pk: [u8; 64],
    pub ts: u64,
    window: u64,
}
impl Policy {
    pub fn load(data: &[u8], net: u64, me: Id, pk: [u8; 64], key: Key) -> Result<Self> {
        ensure!(data.len() >= 126 && word(data) == net, "incorrect network");
        let size = u16::from_be_bytes([data[8], data[9]]) as usize;
        let end = size + 27;
        ensure!(
            data.len() == end + 99 && data[end..end + 3] == [1, 0, 96],
            "bad config size"
        );
        verify(&pk, &data[..end], &data[end + 3..])?;
        ensure!(
            word(&data[end - 8..end]) == (size as u64) << 32,
            "multi-part policy unsupported"
        );
        let fields = parse(&data[10..10 + size])?;
        let num = |s: &str| -> Result<u64> {
            Ok(u64::from_str_radix(
                std::str::from_utf8(fields.get(s).context("missing config field")?)?,
                16,
            )?)
        };
        let ts = num("ts")?;
        ensure!(
            num("nwid")? == net
                && num("id")? == u64::from_str_radix(&hex::encode(me), 16)?
                && ts.abs_diff(now()) < 300_000,
            "stale or mismatched policy"
        );
        ensure!(num("t")? <= 1, "unknown network type");
        let rules = fields.get("R").context("missing rules")?;
        ensure!(
            rules == &[1, 0]
                || rules == &[165, 2, 8, 0, 165, 2, 8, 6, 165, 2, 134, 221, 0, 0, 1, 0],
            "unsupported ZeroTier filter policy"
        );
        let mut ips = fields.get("I").context("missing managed IP")?.as_slice();
        let ip = loop {
            match ips.first() {
                Some(6) if ips.len() >= 19 => ips = &ips[19..],
                Some(4) if ips.len() >= 7 => break Ipv4Addr::new(ips[1], ips[2], ips[3], ips[4]),
                _ => anyhow::bail!("no managed IPv4"),
            }
        };
        let p = Self {
            net,
            ctrl: net.to_be_bytes()[..5].try_into()?,
            ip,
            com: fields.get("C").context("missing membership")?.clone(),
            coo: fields.get("COO").context("missing ownership")?.clone(),
            pk,
            key,
            ts,
            window: num("ctmd")?.min(86400000),
        };
        ensure!(p.owner(me, &p.credentials())? == ip, "wrong address");
        Ok(p)
    }
    pub fn credentials(&self) -> Vec<u8> {
        let mut out = self.com.clone();
        out.extend([0, 0, 0, 0, 0, 0, 0, 0, 1]);
        out.extend(&self.coo);
        out
    }
    pub fn owner(&self, peer: Id, data: &[u8]) -> Result<Ipv4Addr> {
        ensure!(data.len() >= 176 && data[0] == 1, "missing certificate");
        let n = u16::from_be_bytes([data[1], data[2]]) as usize;
        let end = 3 + 24 * n;
        ensure!(
            n >= 3 && data.len() >= end + 110 && data[end..end + 5] == self.ctrl,
            "bad membership"
        );
        verify(&self.pk, &data[3..end], &data[end + 5..end + 101])?;
        ensure!(
            word(&data[3..]) == 0
                && word(&data[11..]).abs_diff(self.ts) <= self.window
                && word(&data[27..]) == 1
                && word(&data[35..]) == self.net
                && word(&data[51..]) == 2
                && data[62..67] == peer,
            "wrong member"
        );
        ensure!(
            data[end + 101..end + 110] == [0, 0, 0, 0, 0, 0, 0, 0, 1],
            "unsupported credentials"
        );
        let c = &data[end + 110..];
        ensure!(
            c.len() >= 141 && word(c) == self.net && word(&c[8..]).abs_diff(self.ts) <= self.window,
            "wrong owner"
        );
        let offset = 30 + u16::from_be_bytes([c[28], c[29]]) as usize * 17;
        ensure!(
            c.len() == offset + 111
                && c[offset..offset + 5] == peer
                && c[offset + 5..offset + 10] == self.ctrl
                && c[offset + 10..offset + 13] == [1, 0, 96]
                && c[c.len() - 2..] == [0, 0],
            "invalid ownership"
        );
        let mut msg = vec![127; 8];
        msg.extend(&c[..offset + 10]);
        msg.extend([0, 0]);
        msg.extend([127; 8]);
        verify(&self.pk, &msg, &c[offset + 13..offset + 109])?;
        c[30..offset]
            .chunks_exact(17)
            .find(|v| v[0] == 2)
            .map(|v| Ipv4Addr::new(v[1], v[2], v[3], v[4]))
            .context("missing IPv4 ownership")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dictionary_rejects_duplicates_and_bad_escapes() {
        assert!(parse(b"id=1\nid=2").is_err());
        assert!(parse(b"id=\\").is_err());
        assert_eq!(parse(b"I=\\n\\0\\e\\\\").unwrap()["I"], [10, 0, 61, 92]);
    }
    #[test]
    fn signatures_bind_controller_and_content() {
        use ed25519_dalek::{Signer, SigningKey};
        let signer = SigningKey::from_bytes(&[5; 32]);
        let mut pk = [0; 64];
        pk[32..].copy_from_slice(signer.verifying_key().as_bytes());
        let msg = b"test network";
        let hash = Sha512::digest(msg);
        let mut sig = signer.sign(&hash[..32]).to_bytes().to_vec();
        sig.extend(&hash[..32]);
        verify(&pk, msg, &sig).unwrap();
        assert!(verify(&pk, b"test network 2", &sig).is_err());
        sig[1] ^= 1;
        assert!(verify(&pk, msg, &sig).is_err());
    }
    #[test]
    fn short_or_unsigned_config_is_rejected() {
        for len in 0..256 {
            let mut buf = vec![0; len];
            if len >= 8 {
                buf[..8].copy_from_slice(&1u64.to_be_bytes());
            }
            assert!(Policy::load(&buf, 1, [2; 5], [0; 64], Zeroizing::new([0; 32])).is_err());
        }
    }
}
