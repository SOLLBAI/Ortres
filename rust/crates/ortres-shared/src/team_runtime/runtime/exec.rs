//! Runs the futures of a [`Runtime`]: they only wait for answers, timers and the save lane.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;
use std::task::{Context, Poll, Waker};

use serde_json::Value;

use super::{Call, CallError, Effect, Runtime, Timer};

pub(super) type Task = Pin<Box<dyn Future<Output = ()>>>;
type Answered = Result<Value, CallError>;

/// Where the answer to one call arrives.
#[derive(Clone, Default)]
pub(super) struct Slot(Rc<RefCell<Option<Answered>>>);

impl Slot {
    pub(super) fn fill(&self, answer: Answered) {
        *self.0.borrow_mut() = Some(answer);
    }
}

impl Future for Slot {
    type Output = Answered;

    fn poll(self: Pin<&mut Self>, _: &mut Context) -> Poll<Answered> {
        let answer = self.0.borrow_mut().take();
        answer.map_or(Poll::Pending, Poll::Ready)
    }
}

/// One holder at a time reads the server's document and saves over it.
pub(super) struct Lane(Runtime);

impl Drop for Lane {
    fn drop(&mut self) {
        let mut inner = self.0.0.borrow_mut();
        inner.lane_busy = false;
        inner.woken = true;
    }
}

struct EnterLane(Runtime);

impl Future for EnterLane {
    type Output = Lane;

    fn poll(self: Pin<&mut Self>, _: &mut Context) -> Poll<Lane> {
        let mut inner = self.0.0.borrow_mut();
        if inner.lane_busy {
            return Poll::Pending;
        }
        inner.lane_busy = true;
        Poll::Ready(Lane(self.0.clone()))
    }
}

impl Runtime {
    /// Runs it up to its first wait now, and the rest as its answers come in.
    pub(super) fn spawn(&self, task: impl Future<Output = ()> + 'static) {
        let mut task: Task = Box::pin(task);
        if !is_done(&mut task) {
            self.0.borrow_mut().tasks.push(task);
        }
    }

    /// Goes on with everything that can, until all of it waits.
    pub(super) fn pump(&self) {
        loop {
            self.look_at_sessions();
            if !std::mem::take(&mut self.0.borrow_mut().woken) {
                break;
            }
            let mut tasks = std::mem::take(&mut self.0.borrow_mut().tasks);
            tasks.retain_mut(|task| !is_done(task));
            let mut inner = self.0.borrow_mut();
            tasks.append(&mut inner.tasks);
            inner.tasks = tasks;
        }
    }

    pub(super) fn call(&self, call: Call) -> impl Future<Output = Answered> + use<> {
        let slot = Slot::default();
        let mut inner = self.0.borrow_mut();
        let id = inner.next_call;
        inner.next_call += 1;
        inner.slots.insert(id, slot.clone());
        inner.effects.push(Effect::Call(id, call));
        slot
    }

    /// Asks for something whose answer changes nothing.
    pub(super) fn send_off(&self, call: Call) {
        drop(self.call(call));
    }

    pub(super) fn lane(&self) -> impl Future<Output = Lane> + use<> {
        EnterLane(self.clone())
    }

    /// Replaces the timer that has this key.
    pub(super) fn set_timer(&self, key: &str, due: i64, run: impl FnOnce(&Self) + 'static) {
        self.clear_timer(key);
        self.0.borrow_mut().timers.push(Timer {
            key: key.into(),
            due,
            run: Box::new(run),
        });
    }

    pub(super) fn clear_timer(&self, key: &str) {
        self.0.borrow_mut().timers.retain(|timer| timer.key != key);
    }

    pub(super) fn has_timer(&self, key: &str) -> bool {
        self.0.borrow().timers.iter().any(|timer| timer.key == key)
    }

    pub(super) fn sleep(&self, key: &str, wait_ms: i64) -> impl Future<Output = Answered> + use<> {
        let slot = Slot::default();
        let filled = slot.clone();
        self.set_timer(key, self.now() + wait_ms, move |this| {
            filled.fill(Ok(Value::Null));
            this.0.borrow_mut().woken = true;
        });
        slot
    }

    /// Ends a sleep now. `false` when nothing sleeps under this key.
    pub(super) fn wake_now(&self, key: &str) -> bool {
        let mut inner = self.0.borrow_mut();
        let Some(at) = inner.timers.iter().position(|timer| timer.key == key) else {
            return false;
        };
        let timer = inner.timers.remove(at);
        drop(inner);
        (timer.run)(self);
        true
    }

    pub(super) fn run_timers(&self) {
        loop {
            let mut inner = self.0.borrow_mut();
            let now = inner.now;
            let Some(due) = inner.timers.iter().position(|timer| timer.due <= now) else {
                return;
            };
            let timer = inner.timers.remove(due);
            drop(inner);
            (timer.run)(self);
        }
    }
}

fn is_done(task: &mut Task) -> bool {
    task.as_mut()
        .poll(&mut Context::from_waker(Waker::noop()))
        .is_ready()
}
