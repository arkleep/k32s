pub const GROUP: [u8; 4] = [224, 0, 0, 251];
pub const PORT: u16 = 5353;

const SERVICE: &[&str] = &["_k32s", "_tcp", "local"];
const INSTANCE: &[&str] = &["k32s", "_k32s", "_tcp", "local"];
const HOST: &[&str] = &["k32s", "local"];
const PTR: u16 = 12;
const SRV: u16 = 33;
const ANY: u16 = 255;
const IN: u16 = 1;
const TTL: u32 = 120;
const RESPONSE: u16 = 0x8400;

fn put_name(out: &mut Vec<u8>, name: &[&str]) {
    for label in name {
        out.push(label.len() as u8);
        out.extend(label.as_bytes());
    }
    out.push(0);
}
fn put16(out: &mut Vec<u8>, value: u16) {
    out.extend(value.to_be_bytes());
}
fn header(id: u16, flags: u16, questions: u16, answers: u16) -> Vec<u8> {
    [id, flags, questions, answers, 0, 0].iter().flat_map(|v| v.to_be_bytes()).collect()
}
fn put_record(out: &mut Vec<u8>, name: &[&str], kind: u16, data: &[u8]) {
    put_name(out, name);
    put16(out, kind);
    put16(out, IN);
    out.extend(TTL.to_be_bytes());
    put16(out, data.len() as u16);
    out.extend(data);
}

pub fn query(id: u16) -> Vec<u8> {
    let mut out = header(id, 0, 1, 0);
    put_name(&mut out, SERVICE);
    put16(&mut out, PTR);
    put16(&mut out, IN);
    out
}

pub fn answer(query: &[u8], port: u16) -> Option<Vec<u8>> {
    let mut at = Reader { data: query, at: 0 };
    let id = at.u16()?;
    if at.u16()? & 0x8000 != 0 {
        return None;
    }
    let questions = at.u16()?;
    at.skip(6)?;
    let asked = (0..questions).map_while(|_| Some((at.name()?, at.u16()?, at.u16()?)));
    let ours = asked.into_iter().any(|(name, kind, _)| name == SERVICE.join(".") && (kind == PTR || kind == ANY));
    if !ours {
        return None;
    }
    let mut out = header(id, RESPONSE, 0, 2);
    let mut instance = Vec::new();
    put_name(&mut instance, INSTANCE);
    put_record(&mut out, SERVICE, PTR, &instance);
    let mut service = vec![0, 0, 0, 0];
    put16(&mut service, port);
    put_name(&mut service, HOST);
    put_record(&mut out, INSTANCE, SRV, &service);
    Some(out)
}

pub fn port(answer: &[u8], id: u16) -> Option<u16> {
    let mut at = Reader { data: answer, at: 0 };
    if at.u16()? != id || at.u16()? & 0xfa0f != 0x8000 {
        return None;
    }
    let (questions, answers, authority, additional) = (at.u16()?, at.u16()?, at.u16()?, at.u16()?);
    for _ in 0..questions {
        at.name()?;
        at.skip(4)?;
    }

    let mut instances = Vec::new();
    let mut services = Vec::new();
    for (count, usable) in [(answers, true), (authority, false), (additional, true)] {
        for _ in 0..count {
            let (name, kind, class) = (at.name()?, at.u16()?, at.u16()? & 0x7fff);
            let live = (at.u16()?, at.u16()?) != (0, 0);
            let len = at.u16()? as usize;
            let end = at.at.checked_add(len).filter(|end| *end <= answer.len())?;
            match kind {
                PTR if usable && live && class == IN && name == SERVICE.join(".") => instances.push(at.name()?),
                SRV if usable && live && class == IN => {
                    at.skip(4)?;
                    let port = at.u16()?;
                    if !at.name()?.is_empty() && port != 0 {
                        services.push((name, port));
                    }
                }
                _ => at.skip(len)?,
            }
            if at.at != end {
                return None;
            }
        }
    }
    services.into_iter().find(|(name, _)| instances.contains(name)).map(|(_, port)| port)
}

struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}
impl Reader<'_> {
    fn skip(&mut self, len: usize) -> Option<()> {
        self.at = self.at.checked_add(len).filter(|at| *at <= self.data.len())?;
        Some(())
    }
    fn u8(&mut self) -> Option<u8> {
        let value = *self.data.get(self.at)?;
        self.at += 1;
        Some(value)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_be_bytes([self.u8()?, self.u8()?]))
    }
    fn name(&mut self) -> Option<String> {
        let mut labels = Vec::new();
        let mut resume = None;
        for _ in 0..64 {
            let len = self.u8()? as usize;
            match len {
                0 => {
                    self.at = resume.unwrap_or(self.at);
                    return Some(labels.join("."));
                }
                1..=63 => {
                    let label = self.data.get(self.at..self.at + len)?;
                    labels.push(String::from_utf8_lossy(label).to_ascii_lowercase());
                    self.at += len;
                }
                192.. => {
                    let target = (len & 63) << 8 | self.u8()? as usize;
                    resume.get_or_insert(self.at);
                    self.at = target;
                }
                _ => return None,
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_port() {
        let reply = answer(&query(77), 6532).unwrap();
        assert_eq!(port(&reply, 77), Some(6532));
        assert_eq!(port(&reply, 78), None);
        assert_eq!(answer(&reply, 1), None);
    }

    fn bonjour() -> Vec<u8> {
        let mut reply = query(77);
        reply[2..4].copy_from_slice(&RESPONSE.to_be_bytes());
        reply[7] = 1;
        reply[11] = 2;
        reply.extend(b"\xc0\x0c\x00\x0c\x00\x01\x00\x00\x00\x0a\x00\x07\x04k32s\xc0\x0c");
        reply.extend(b"\xc0\x2e\x00\x10\x00\x01\x00\x00\x00\x0a\x00\x01\x00");
        reply.extend(b"\xc0\x2e\x00\x21\x80\x01\x00\x00\x00\x0a\x00\x0d");
        reply.extend(b"\x00\x00\x00\x00\x1b\x58\x04host\xc0\x17");
        reply
    }

    #[test]
    fn reads_bonjour_additional_records() {
        let mut reply = bonjour();
        assert_eq!(port(&reply, 77), Some(7000));
        assert_eq!(port(&reply, 78), None);
        reply[47..51].copy_from_slice(b"desk");
        assert_eq!(port(&reply, 77), Some(7000));
        for n in 0..reply.len() {
            assert_eq!(port(&reply[..n], 77), None);
        }
    }

    #[test]
    fn ignores_unrelated_and_invalid_records() {
        let mut other = bonjour();
        other[13] = b'x';
        assert_eq!(port(&other, 77), None);
        let mut missing = bonjour();
        missing[11] = 1;
        assert_eq!(port(&missing, 77), None);
        let mut short = bonjour();
        let size = short.len() - 14;
        short[size] = 6;
        assert_eq!(port(&short, 77), None);
        let mut unrelated = bonjour();
        unrelated[11] += 1;
        let mut service = vec![0, 0, 0, 0, 0, 80];
        put_name(&mut service, HOST);
        put_record(&mut unrelated, &["other", "_k32s", "_tcp", "local"], SRV, &service);
        assert_eq!(port(&unrelated, 77), Some(7000));
    }

    #[test]
    fn ignores_other_services() {
        let mut other = query(1);
        other[13] = b'x';
        assert_eq!(answer(&other, 6532), None);
    }

    #[test]
    fn survives_damage() {
        let reply = answer(&query(77), 6532).unwrap();
        for len in 0..reply.len() - 6 {
            port(&reply[..len], 77);
        }
        for at in 0..reply.len() {
            for value in [0, 63, 192, 255] {
                let mut bad = reply.clone();
                bad[at] = value;
                port(&bad, 77);
                answer(&bad, 1);
            }
        }
        let mut looped = query(1);
        looped[12] = 192;
        looped[13] = 12;
        assert_eq!(answer(&looped, 1), None);
    }
}
