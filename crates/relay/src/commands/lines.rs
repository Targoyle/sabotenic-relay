use std::io::{self, BufRead};

const MAX_LINES_PER_CHUNK: usize = 256;
const MAX_BYTES_PER_CHUNK: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Line {
    pub number: u64,
    pub text: LineText,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LineText {
    Whole(Vec<u8>),
    TooLong,
}

#[derive(Debug)]
pub struct Lines<R> {
    input: R,
    max_bytes: usize,
    lines_read: u64,
}

impl<R: BufRead> Lines<R> {
    pub fn new(input: R, max_bytes: usize) -> Self {
        Self {
            input,
            max_bytes,
            lines_read: 0,
        }
    }

    pub fn next_chunk(&mut self) -> io::Result<Vec<Line>> {
        let mut chunk = Vec::new();
        let mut bytes = 0;
        while chunk.len() < MAX_LINES_PER_CHUNK && bytes < MAX_BYTES_PER_CHUNK {
            let Some(line) = self.next_line()? else {
                break;
            };
            if let LineText::Whole(text) = &line.text {
                bytes += text.len();
            }
            chunk.push(line);
        }
        Ok(chunk)
    }

    fn next_line(&mut self) -> io::Result<Option<Line>> {
        let max_with_newline = u64::try_from(self.max_bytes)
            .unwrap_or(u64::MAX)
            .saturating_add(1);
        loop {
            let mut text = Vec::new();
            let mut limited = io::Read::take(&mut self.input, max_with_newline);
            if limited.read_until(b'\n', &mut text)? == 0 {
                return Ok(None);
            }
            self.lines_read += 1;
            let is_whole = text.pop_if(|last| *last == b'\n').is_some();
            let text = if text.len() > self.max_bytes {
                if !is_whole {
                    self.input.skip_until(b'\n')?;
                }
                LineText::TooLong
            } else if text.iter().all(u8::is_ascii_whitespace) {
                continue;
            } else {
                LineText::Whole(text)
            };
            return Ok(Some(Line {
                number: self.lines_read,
                text,
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(input: &[u8], max_bytes: usize) -> Vec<(u64, Option<String>)> {
        let mut lines = Lines::new(input, max_bytes);
        let mut read = Vec::new();
        loop {
            let chunk = lines.next_chunk().unwrap();
            if chunk.is_empty() {
                return read;
            }
            read.extend(chunk.into_iter().map(|line| match line.text {
                LineText::Whole(text) => (line.number, Some(String::from_utf8(text).unwrap())),
                LineText::TooLong => (line.number, None),
            }));
        }
    }

    fn whole(number: u64, text: &str) -> (u64, Option<String>) {
        (number, Some(text.to_owned()))
    }

    #[test]
    fn 上限ちょうどの行まで読み_長い行は番号だけを返して次の行へ進む() {
        for long in ["12345", "123456", &"x".repeat(100_000)] {
            let input = format!("1234\n{long}\nab\n{long}");
            assert_eq!(
                read(input.as_bytes(), 4),
                [whole(1, "1234"), (2, None), whole(3, "ab"), (4, None)]
            );
        }
    }

    #[test]
    fn 空白だけの行は飛ばし_行番号には数える() {
        let input = b"\n \t\r\na\r\n\n\nb";
        assert_eq!(read(input, 10), [whole(3, "a\r"), whole(6, "b")]);
        assert!(read(b"", 10).is_empty());
        assert!(read(b"\n\n", 10).is_empty());
    }

    #[test]
    fn 行数とバイト数の上限で区切る() {
        let many = "x\n".repeat(MAX_LINES_PER_CHUNK + 1);
        let mut lines = Lines::new(many.as_bytes(), 10);
        assert_eq!(lines.next_chunk().unwrap().len(), MAX_LINES_PER_CHUNK);
        assert_eq!(lines.next_chunk().unwrap().len(), 1);
        assert!(lines.next_chunk().unwrap().is_empty());

        let long = format!("{}\n", "x".repeat(MAX_BYTES_PER_CHUNK / 2)).repeat(3);
        let mut lines = Lines::new(long.as_bytes(), MAX_BYTES_PER_CHUNK);
        assert_eq!(lines.next_chunk().unwrap().len(), 2);
        assert_eq!(lines.next_chunk().unwrap().len(), 1);
    }
}
