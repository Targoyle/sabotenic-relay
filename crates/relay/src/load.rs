use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Load {
    pub values: usize,
    pub bytes: usize,
}

impl Load {
    pub const fn of_bytes(bytes: usize) -> Self {
        Self { values: 0, bytes }
    }

    #[cfg(test)]
    pub const UNLIMITED: Self = Self {
        values: usize::MAX,
        bytes: usize::MAX,
    };

    pub fn saturating_sub(self, other: Self) -> Self {
        Self {
            values: self.values.saturating_sub(other.values),
            bytes: self.bytes.saturating_sub(other.bytes),
        }
    }

    fn min(self, other: Self) -> Self {
        Self {
            values: self.values.min(other.values),
            bytes: self.bytes.min(other.bytes),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OverLimit {
    Values,
    Bytes,
    BytesOfNetwork,
}

#[derive(Debug, Clone)]
struct SharedLoad {
    used: Arc<Mutex<Load>>,
    max: Load,
}

impl SharedLoad {
    fn with_limit(max: Load) -> Self {
        Self {
            used: Arc::default(),
            max,
        }
    }

    fn lock(&self) -> MutexGuard<'_, Load> {
        self.used.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn try_add(&self, amount: Load) -> Result<(), OverLimit> {
        let within = |used: usize, amount: usize, max: usize| {
            used.checked_add(amount).filter(|sum| *sum <= max)
        };
        let mut used = self.lock();
        *used = Load {
            values: within(used.values, amount.values, self.max.values).ok_or(OverLimit::Values)?,
            bytes: within(used.bytes, amount.bytes, self.max.bytes).ok_or(OverLimit::Bytes)?,
        };
        Ok(())
    }

    fn give_back(&self, amount: Load) {
        let mut used = self.lock();
        *used = used.saturating_sub(amount);
    }
}

#[derive(Debug, Clone)]
pub struct SourceLoad {
    own: SharedLoad,
    network: Option<SharedLoad>,
}

impl SourceLoad {
    pub fn with_limit(max: Load) -> Self {
        Self {
            own: SharedLoad::with_limit(max),
            network: None,
        }
    }

    pub fn within(self, network: Option<&Self>) -> Self {
        Self {
            own: self.own,
            network: network.map(|network| network.own.clone()),
        }
    }

    pub fn used(&self) -> Load {
        *self.own.lock()
    }

    fn try_add(&self, amount: Load) -> Result<(), OverLimit> {
        self.own.try_add(amount)?;
        let Some(network) = &self.network else {
            return Ok(());
        };
        network.try_add(amount).map_err(|_| {
            self.own.give_back(amount);
            OverLimit::BytesOfNetwork
        })
    }

    fn give_back(&self, amount: Load) {
        self.own.give_back(amount);
        if let Some(network) = &self.network {
            network.give_back(amount);
        }
    }
}

#[derive(Debug)]
pub struct ConnectionLoad {
    used: Load,
    source: SourceLoad,
}

impl ConnectionLoad {
    pub fn new(source: SourceLoad) -> Self {
        Self {
            used: Load::default(),
            source,
        }
    }

    pub fn used(&self) -> Load {
        self.used
    }

    pub fn try_add(&mut self, amount: Load) -> Result<(), OverLimit> {
        self.source.try_add(amount)?;
        self.used.values += amount.values;
        self.used.bytes += amount.bytes;
        Ok(())
    }

    pub fn give_back(&mut self, amount: Load) {
        let returned = amount.min(self.used);
        self.used = self.used.saturating_sub(returned);
        self.source.give_back(returned);
    }

    pub fn give_back_everything(&mut self) {
        self.give_back(self.used);
    }
}

impl Drop for ConnectionLoad {
    fn drop(&mut self) {
        self.give_back_everything();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: Load = load(10, 1000);

    const fn load(values: usize, bytes: usize) -> Load {
        Load { values, bytes }
    }

    #[test]
    fn 接続元の合計上限を超える分は拒否し計上しない() {
        let source = SourceLoad::with_limit(MAX);
        let mut first = ConnectionLoad::new(source.clone());
        let mut second = ConnectionLoad::new(source.clone());
        assert_eq!(first.try_add(load(6, 500)), Ok(()));
        assert_eq!(second.try_add(load(5, 0)), Err(OverLimit::Values));
        assert_eq!(second.try_add(load(4, 501)), Err(OverLimit::Bytes));
        assert_eq!(second.try_add(load(4, 500)), Ok(()));
        assert_eq!(first.try_add(load(1, 0)), Err(OverLimit::Values));
        assert_eq!(first.try_add(load(0, 1)), Err(OverLimit::Bytes));
        assert_eq!(first.try_add(load(usize::MAX, 0)), Err(OverLimit::Values));
        assert_eq!(first.try_add(load(0, usize::MAX)), Err(OverLimit::Bytes));
        assert_eq!(first.used(), load(6, 500));
        assert_eq!(second.used(), load(4, 500));
        assert_eq!(source.used(), MAX);
        first.give_back(load(2, 300));
        assert_eq!(second.try_add(load(2, 300)), Ok(()));
        assert_eq!(first.used(), load(4, 200));
        assert_eq!(second.used(), load(6, 800));
        assert_eq!(source.used(), MAX);
    }

    #[test]
    fn ネットワークの合計上限を超える分は拒否し_接続元の分にも残さない() {
        let network = SourceLoad::with_limit(load(usize::MAX, 1500));
        let source = || SourceLoad::with_limit(MAX).within(Some(&network));
        let (first_source, second_source) = (source(), source());
        let mut first = ConnectionLoad::new(first_source.clone());
        let mut second = ConnectionLoad::new(second_source.clone());
        assert_eq!(first.try_add(load(10, 1000)), Ok(()));
        assert_eq!(first.try_add(load(0, 1)), Err(OverLimit::Bytes));
        assert_eq!(
            second.try_add(load(10, 501)),
            Err(OverLimit::BytesOfNetwork)
        );
        assert_eq!(second.used(), Load::default());
        assert_eq!(second_source.used(), Load::default());
        assert_eq!(second.try_add(load(10, 500)), Ok(()));
        first.give_back(load(0, 100));
        assert_eq!(first_source.used(), load(10, 900));
        assert_eq!(second.try_add(load(0, 100)), Ok(()));
        assert_eq!(second.try_add(load(0, 1)), Err(OverLimit::BytesOfNetwork));
        drop(first);
        assert_eq!(second.try_add(load(0, 400)), Ok(()));
        drop(second);
        assert_eq!(network.used(), Load::default());
    }

    #[test]
    fn 二重返却やドロップをしても他接続の使用量は減らない() {
        let source = SourceLoad::with_limit(MAX);
        let mut staying = ConnectionLoad::new(source.clone());
        assert!(staying.try_add(load(3, 300)).is_ok());
        let mut leaving = ConnectionLoad::new(source.clone());
        assert!(leaving.try_add(load(7, 700)).is_ok());
        leaving.give_back_everything();
        leaving.give_back(load(7, 700));
        assert_eq!(source.used(), load(3, 300));
        assert!(leaving.try_add(load(5, 500)).is_ok());
        drop(leaving);
        assert_eq!(source.used(), load(3, 300));
    }

    #[test]
    fn 上限なしなら制限しない() {
        let mut unlimited = ConnectionLoad::new(SourceLoad::with_limit(Load::UNLIMITED));
        assert!(unlimited.try_add(Load::UNLIMITED).is_ok());
        assert!(unlimited.try_add(load(1, 0)).is_err());
        unlimited.give_back_everything();
        assert!(unlimited.try_add(load(1, 1)).is_ok());
    }

    #[test]
    fn 複数のスレッドから足しても上限を超えず_全部戻れば_0_になる() {
        let source = SourceLoad::with_limit(MAX);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let mut own = ConnectionLoad::new(source.clone());
                    for round in 0..10_000 {
                        if own.try_add(load(3, 300)).is_ok() {
                            let used = source.used();
                            assert!(used.values <= MAX.values && used.bytes <= MAX.bytes);
                        } else if round % 2 == 0 {
                            own.give_back_everything();
                        } else {
                            own.give_back(load(3, 300));
                        }
                    }
                });
            }
        });
        assert_eq!(source.used(), Load::default());
    }
}
