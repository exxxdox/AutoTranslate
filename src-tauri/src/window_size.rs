use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::Duration;

enum Message {
    Resize([f64; 2]),
    Save([f64; 2]),
    Flush(mpsc::Sender<()>),
}

pub(crate) struct Writer(mpsc::Sender<Message>);

impl Writer {
    pub(crate) fn spawn(mut write: impl FnMut([f64; 2]) + Send + 'static) -> Self {
        let (sender, receiver) = mpsc::channel();
        std::thread::spawn(move || {
            let mut pending = None;
            loop {
                let result = if pending.is_some() {
                    // Coalesce drag events while still honoring close and quit immediately.
                    receiver.recv_timeout(Duration::from_millis(300))
                } else {
                    receiver.recv().map_err(|_| RecvTimeoutError::Disconnected)
                };
                match result {
                    Ok(Message::Resize(size)) => pending = Some(size),
                    Ok(Message::Save(size)) => {
                        pending = None;
                        write(size);
                    }
                    Ok(Message::Flush(done)) => {
                        if let Some(size) = pending.take() {
                            write(size);
                        }
                        let _ = done.send(());
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        if let Some(size) = pending.take() {
                            write(size);
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        });
        Self(sender)
    }

    pub(crate) fn resize(&self, size: [f64; 2]) {
        let _ = self.0.send(Message::Resize(size));
    }

    pub(crate) fn save(&self, size: [f64; 2]) {
        let _ = self.0.send(Message::Save(size));
    }

    pub(crate) fn flush(&self) {
        let (done, flushed) = mpsc::channel();
        if self.0.send(Message::Flush(done)).is_ok() {
            let _ = flushed.recv();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flush_writes_the_latest_resize_before_returning() {
        let (writes, saved) = mpsc::channel();
        let writer = Writer::spawn(move |size| writes.send(size).unwrap());
        writer.resize([800.0, 680.0]);
        writer.resize([900.0, 720.0]);
        writer.flush();
        assert_eq!(saved.try_iter().last(), Some([900.0, 720.0]));
        writer.flush();
        assert!(saved.try_recv().is_err());
    }

    #[test]
    fn a_close_saves_the_final_size_ahead_of_quit() {
        let (writes, saved) = mpsc::channel();
        let writer = Writer::spawn(move |size| writes.send(size).unwrap());
        writer.resize([800.0, 680.0]);
        writer.save([900.0, 720.0]);
        writer.flush();
        assert_eq!(saved.try_iter().last(), Some([900.0, 720.0]));
    }
}
