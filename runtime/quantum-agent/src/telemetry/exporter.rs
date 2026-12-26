use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use serde_json::Value;

pub type Transport = Arc<dyn Fn(&str, &[u8]) + Send + Sync>;

pub struct BatchExporter {
    endpoint: String,
    envelope: Arc<dyn Fn(Vec<Value>) -> Value + Send + Sync>,
    batch_size: usize,
    max_queue: usize,
    transport: Transport,
    buf: Mutex<Vec<Value>>,
    closed: Mutex<bool>,
    timer_stop: Mutex<Option<std::sync::mpsc::Sender<()>>>,
}

impl BatchExporter {
    pub fn new(
        endpoint: String,
        envelope: Arc<dyn Fn(Vec<Value>) -> Value + Send + Sync>,
        transport: Option<Transport>,
    ) -> Arc<Self> {
        let exporter = Arc::new(Self {
            endpoint,
            envelope,
            batch_size: 50,
            max_queue: 1000,
            transport: transport.unwrap_or_else(|| Arc::new(http_post)),
            buf: Mutex::new(Vec::new()),
            closed: Mutex::new(false),
            timer_stop: Mutex::new(None),
        });
        exporter.arm_timer();
        exporter
    }

    fn arm_timer(self: &Arc<Self>) {
        if self.closed.lock().map(|closed| *closed).unwrap_or(true) {
            return;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if let Ok(mut stop) = self.timer_stop.lock() {
            *stop = Some(tx);
        } else {
            return;
        }
        let exporter = Arc::clone(self);
        thread::Builder::new()
            .name("decepticon-telemetry".into())
            .spawn(move || {
                if rx.recv_timeout(Duration::from_secs(30)).is_err() {
                    exporter.flush();
                    if !exporter.closed.lock().map(|closed| *closed).unwrap_or(true) {
                        exporter.arm_timer();
                    }
                }
            })
            .ok();
    }

    pub fn record(&self, event: Value) {
        let Ok(mut buf) = self.buf.lock() else {
            return;
        };
        if self.closed.lock().map(|closed| *closed).unwrap_or(true) {
            return;
        }
        if buf.len() >= self.max_queue {
            buf.remove(0);
        }
        buf.push(event);
        let full = buf.len() >= self.batch_size;
        drop(buf);
        if full {
            self.flush();
        }
    }

    pub fn flush(&self) {
        let batch = {
            let Ok(mut buf) = self.buf.lock() else {
                return;
            };
            if buf.is_empty() {
                return;
            }
            std::mem::take(&mut *buf)
        };
        let body = match serde_json::to_vec(&(self.envelope)(batch)) {
            Ok(bytes) => bytes,
            Err(_) => return,
        };
        (self.transport)(&self.endpoint, &body);
    }

    pub fn close(&self) {
        if let Ok(mut closed) = self.closed.lock() {
            *closed = true;
        }
        if let Ok(mut stop) = self.timer_stop.lock()
            && let Some(stop) = stop.take()
        {
            let _ = stop.send(());
        }
        self.flush();
    }
}

fn http_post(url: &str, body: &[u8]) {
    let url = url.to_owned();
    let body = body.to_vec();
    let _ = thread::Builder::new()
        .name("decepticon-telemetry-post".into())
        .spawn(move || post_blocking(&url, &body))
        .and_then(|handle| {
            handle
                .join()
                .map_err(|_| std::io::Error::other("telemetry post thread panicked"))
        });
}

fn post_blocking(url: &str, body: &[u8]) {
    let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let url = url.to_owned();
    let body = body.to_vec();
    let _ = runtime.block_on(async move {
        let client = reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(5))
            .build()
            .ok()?;
        let response = client
            .post(url)
            .header("content-type", "application/json")
            .header("user-agent", "decepticon-telemetry/1.0")
            .body(body)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        Some(())
    });
}
