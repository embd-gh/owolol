use std::cell::RefCell;
use tokio::sync::mpsc;

/// Sends commands to the device thread if there is one. It never blocks the UI: the queue has no
/// limit, and the device thread only acts on the last command for each setting.
pub struct OptionalSender<T> {
    sender: Option<mpsc::UnboundedSender<T>>,
    sent: RefCell<Vec<T>>,
}

impl<T: Clone> OptionalSender<T> {
    pub fn new(sender: Option<mpsc::UnboundedSender<T>>) -> Self {
        Self {
            sender,
            sent: RefCell::new(Vec::new()),
        }
    }

    pub fn send(&self, value: impl Into<T>) {
        if let Some(sender) = &self.sender {
            let value = value.into();
            // an error means that the device thread is gone, which the UI notices by itself
            if sender.send(value.clone()).is_ok() {
                self.sent.borrow_mut().push(value);
            }
        }
    }

    /// What was sent since the last call, so the UI can show it before the device confirms it.
    pub fn take_sent(&self) -> Vec<T> {
        self.sent.take()
    }
}
