//! Bounded in-process delegation. The runtime owns authorization and dispatch.
//! A ledger belongs to one manager and never stores inputs or outputs.
use std::{collections::HashMap, sync::Mutex};
use tokio::{sync::watch, time::Instant};
use toma_core::{Error, Result};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TaskStatus {
    Running,
    Cancelling,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    /// The caller dropped the future without observing its result.
    Interrupted,
}

#[derive(Clone)]
pub struct TaskSignal {
    deadline: Instant,
    stop: watch::Sender<bool>,
}

impl TaskSignal {
    /// A detached deadline for a task whose cancellation is managed by a durable ledger.
    pub fn until(deadline: Instant) -> Self {
        Self {
            deadline,
            stop: watch::channel(false).0,
        }
    }

    pub fn deadline(&self) -> Instant {
        self.deadline
    }

    pub fn check(&self) -> Result<()> {
        if *self.stop.borrow() {
            Err(Error::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(Error::Timeout)
        } else {
            Ok(())
        }
    }

    pub async fn cancelled(&self) {
        let mut rx = self.stop.subscribe();
        let _ = rx.wait_for(|stop| *stop).await;
    }
}

enum Entry {
    Live(TaskSignal),
    Done(TaskStatus),
}

#[derive(Default)]
struct State {
    tasks: HashMap<String, Entry>,
    active: usize,
}

pub struct TaskBook {
    state: Mutex<State>,
    max_tasks: usize,
    max_in_flight: usize,
}

impl TaskBook {
    pub fn new(max_tasks: usize, max_in_flight: usize) -> Result<Self> {
        if !(1..=4096).contains(&max_tasks) || !(1..=max_tasks).contains(&max_in_flight) {
            return Err(Error::InvalidInput);
        }
        Ok(Self {
            state: Mutex::default(),
            max_tasks,
            max_in_flight,
        })
    }

    /// A failed admission consumes no ID. Once admitted, an ID cannot be reused.
    pub fn claim<'a>(&'a self, id: &'a str, deadline: Instant) -> Result<TaskLease<'a>> {
        if !toma_core::valid_task_id(id) {
            return Err(Error::InvalidInput);
        }
        let mut state = self.state.lock().map_err(|_| Error::Unavailable)?;
        if state.tasks.contains_key(id) {
            return Err(Error::Conflict);
        }
        if state.tasks.len() >= self.max_tasks || state.active >= self.max_in_flight {
            return Err(Error::Full);
        }
        let signal = TaskSignal::until(deadline);
        signal.check()?;
        state.active += 1;
        state
            .tasks
            .insert(id.to_owned(), Entry::Live(signal.clone()));
        Ok(TaskLease {
            book: self,
            id,
            signal,
            settled: false,
        })
    }

    pub fn status(&self, id: &str) -> Result<TaskStatus> {
        let state = self.state.lock().map_err(|_| Error::Unavailable)?;
        match state.tasks.get(id) {
            Some(Entry::Live(signal)) if *signal.stop.borrow() => Ok(TaskStatus::Cancelling),
            Some(Entry::Live(_)) => Ok(TaskStatus::Running),
            Some(Entry::Done(status)) => Ok(*status),
            None => Err(Error::Unavailable),
        }
    }

    /// A cancellation wins only if it precedes settlement. Capacity is held
    /// until the worker has actually stopped, including on future drop.
    pub fn cancel(&self, id: &str) -> Result<()> {
        let state = self.state.lock().map_err(|_| Error::Unavailable)?;
        match state.tasks.get(id) {
            Some(Entry::Live(signal)) => {
                signal.stop.send_replace(true);
                Ok(())
            }
            Some(Entry::Done(_)) => Err(Error::Conflict),
            None => Err(Error::Unavailable),
        }
    }
}

pub struct TaskLease<'a> {
    book: &'a TaskBook,
    id: &'a str,
    signal: TaskSignal,
    settled: bool,
}

impl TaskLease<'_> {
    pub fn signal(&self) -> TaskSignal {
        self.signal.clone()
    }

    pub fn finish<T>(mut self, outcome: Result<T>) -> Result<T> {
        let mut state = self.book.state.lock().map_err(|_| Error::Unavailable)?;
        let gate = self.signal.check();
        let status = match gate.as_ref().and(outcome.as_ref()) {
            Ok(_) => TaskStatus::Completed,
            Err(Error::Cancelled) => TaskStatus::Cancelled,
            Err(Error::Timeout) => TaskStatus::TimedOut,
            Err(_) => TaskStatus::Failed,
        };
        *state.tasks.get_mut(self.id).ok_or(Error::Unavailable)? = Entry::Done(status);
        state.active -= 1;
        self.settled = true;
        drop(state);
        gate.and(outcome)
    }
}

impl Drop for TaskLease<'_> {
    fn drop(&mut self) {
        if !self.settled
            && let Ok(mut state) = self.book.state.lock()
            && let Some(entry) = state.tasks.get_mut(self.id)
        {
            *entry = Entry::Done(TaskStatus::Interrupted);
            state.active -= 1;
        }
    }
}
