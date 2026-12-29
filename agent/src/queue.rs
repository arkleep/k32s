use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex};

pub struct Queue<T>(Arc<(Mutex<VecDeque<T>>, Condvar)>);

impl<T> Default for Queue<T> {
    fn default() -> Self {
        Queue(Arc::new((Mutex::new(VecDeque::new()), Condvar::new())))
    }
}

impl<T> Clone for Queue<T> {
    fn clone(&self) -> Self {
        Queue(self.0.clone())
    }
}

impl<T> Queue<T> {
    pub fn send(&self, item: T) {
        self.0 .0.lock().unwrap().push_back(item);
        self.0 .1.notify_one();
    }

    pub fn recv(&self) -> T {
        let mut items = self.0 .0.lock().unwrap();
        loop {
            if let Some(item) = items.pop_front() {
                return item;
            }
            items = self.0 .1.wait(items).unwrap();
        }
    }
}
