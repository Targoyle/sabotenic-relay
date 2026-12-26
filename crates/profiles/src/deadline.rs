use std::io::{self, ErrorKind, Read, Write};
use std::net::TcpStream;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub struct Deadline(Instant);

impl Deadline {
    pub fn after(timeout: Duration) -> Self {
        let now = Instant::now();
        Self(now.checked_add(timeout).unwrap_or(now))
    }

    pub fn remaining(self) -> io::Result<Duration> {
        let remaining = self.0.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(timed_out());
        }
        Ok(remaining)
    }
}

pub fn timed_out() -> io::Error {
    io::Error::new(ErrorKind::TimedOut, "the time limit was reached")
}

pub trait Timeouts {
    fn limit_read(&self, timeout: Duration) -> io::Result<()>;
    fn limit_write(&self, timeout: Duration) -> io::Result<()>;
}

impl Timeouts for TcpStream {
    fn limit_read(&self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))
    }

    fn limit_write(&self, timeout: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(timeout))
    }
}

#[cfg(unix)]
impl Timeouts for UnixStream {
    fn limit_read(&self, timeout: Duration) -> io::Result<()> {
        self.set_read_timeout(Some(timeout))
    }

    fn limit_write(&self, timeout: Duration) -> io::Result<()> {
        self.set_write_timeout(Some(timeout))
    }
}

#[derive(Debug)]
pub struct DeadlineStream<S> {
    stream: S,
    deadline: Deadline,
}

impl<S> DeadlineStream<S> {
    pub fn new(stream: S, deadline: Deadline) -> Self {
        Self { stream, deadline }
    }

    pub fn set_deadline(&mut self, deadline: Deadline) {
        self.deadline = deadline;
    }
}

impl<S: Read + Timeouts> Read for DeadlineStream<S> {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        loop {
            self.stream.limit_read(self.deadline.remaining()?)?;
            match self.stream.read(buffer) {
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                result => return result.map_err(name_the_time_limit),
            }
        }
    }
}

impl<S: Write + Timeouts> Write for DeadlineStream<S> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        loop {
            self.stream.limit_write(self.deadline.remaining()?)?;
            match self.stream.write(bytes) {
                Ok(0) if !bytes.is_empty() => return Err(ErrorKind::WriteZero.into()),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                result => return result.map_err(name_the_time_limit),
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

fn name_the_time_limit(error: io::Error) -> io::Error {
    match error.kind() {
        ErrorKind::WouldBlock | ErrorKind::TimedOut => timed_out(),
        _ => error,
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};

    use super::*;

    #[derive(Default)]
    struct Scripted {
        results: RefCell<Vec<io::Result<usize>>>,
        last_limit: Cell<Duration>,
    }

    impl Scripted {
        fn next(&self) -> io::Result<usize> {
            self.results.borrow_mut().remove(0)
        }
    }

    impl Timeouts for Scripted {
        fn limit_read(&self, timeout: Duration) -> io::Result<()> {
            self.last_limit.set(timeout);
            Ok(())
        }

        fn limit_write(&self, timeout: Duration) -> io::Result<()> {
            self.last_limit.set(timeout);
            Ok(())
        }
    }

    impl Read for Scripted {
        fn read(&mut self, _buffer: &mut [u8]) -> io::Result<usize> {
            self.next()
        }
    }

    impl Write for Scripted {
        fn write(&mut self, _bytes: &[u8]) -> io::Result<usize> {
            self.next()
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    fn stream(results: Vec<io::Result<usize>>, timeout: Duration) -> DeadlineStream<Scripted> {
        let scripted = Scripted {
            results: RefCell::new(results),
            ..Scripted::default()
        };
        DeadlineStream::new(scripted, Deadline::after(timeout))
    }

    const MINUTE: Duration = Duration::from_secs(60);

    #[test]
    fn 残り時間を読み書きの上限にする() {
        let mut stream = stream(vec![Ok(1), Ok(1)], MINUTE);
        assert_eq!(stream.read(&mut [0; 1]).unwrap(), 1);
        let first = stream.stream.last_limit.get();
        assert!(first <= MINUTE && !first.is_zero());
        assert_eq!(stream.write(b"x").unwrap(), 1);
        assert!(stream.stream.last_limit.get() <= first);
    }

    #[test]
    fn 期限を過ぎたら_読める状態でも読まない() {
        let mut stream = stream(vec![Ok(1), Ok(1)], Duration::ZERO);
        let read = stream.read(&mut [0; 1]).unwrap_err();
        let written = stream.write(b"x").unwrap_err();
        assert_eq!(read.kind(), ErrorKind::TimedOut);
        assert_eq!(written.kind(), ErrorKind::TimedOut);
        stream.set_deadline(Deadline::after(MINUTE));
        assert!(stream.read(&mut [0; 1]).is_ok());
    }

    #[test]
    fn シグナルによる中断はやり直し_時間切れは同じ種類のエラーにそろえる() {
        let results = vec![Err(ErrorKind::Interrupted.into()), Ok(3)];
        assert_eq!(stream(results, MINUTE).read(&mut [0; 3]).unwrap(), 3);
        for kind in [ErrorKind::WouldBlock, ErrorKind::TimedOut] {
            let error = stream(vec![Err(kind.into())], MINUTE)
                .read(&mut [0; 1])
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::TimedOut);
        }
        let error = stream(vec![Ok(0)], MINUTE).write(b"x").unwrap_err();
        assert_eq!(error.kind(), ErrorKind::WriteZero);
    }
}
