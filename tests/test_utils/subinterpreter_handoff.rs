use std::ffi::CStr;
use std::sync::mpsc::{Sender, channel, sync_channel};
use std::thread;
use std::time::Duration;

use super::subinterpreters::Interpreter;

// The list lives on the value stored by the imported extension. Reading an
// unmodified module returns zero. Each append mutates only that module's list.
const SETUP: &CStr = c"
from owned_state import shared_counter

def handoff_total(delta=None):
    state = owned_state.get_or_init(unexpected_call)
    if delta is not None:
        if not hasattr(state, 'numbers'):
            state.numbers = []
        state.numbers.append(delta)
    return sum(getattr(state, 'numbers', ()))
";

struct Request {
    interpreter: i64,
    delta: Option<i64>,
    reply: Sender<Result<i64, String>>,
}

pub fn check(first: &Interpreter<'_>, survivor: &Interpreter<'_>) -> Result<i64, String> {
    exchange(first, survivor, None)
}

pub fn check_after_restart(
    replacement: &Interpreter<'_>,
    survivor: &Interpreter<'_>,
    previous_id: i64,
) -> Result<i64, String> {
    exchange(replacement, survivor, Some(previous_id))
}

fn exchange(
    first: &Interpreter<'_>,
    survivor: &Interpreter<'_>,
    previous_id: Option<i64>,
) -> Result<i64, String> {
    first.run(SETUP)?;
    survivor.run(SETUP)?;
    let first_id = first.id();
    let survivor_id = survivor.id();
    assert_ne!(first_id, survivor_id);
    // This counter is intentionally stored in synchronized Rust memory. Both
    // module instances observe the same increments, including across a restart.
    if previous_id.is_none() {
        assert_eq!(first.call_integer(c"shared_counter", Some(10))?, 0);
        assert_eq!(survivor.call_integer(c"shared_counter", Some(32))?, 10);
    }
    assert_eq!(first.call_integer(c"shared_counter", Some(0))?, 42);
    assert_eq!(survivor.call_integer(c"shared_counter", Some(0))?, 42);
    let (submit, jobs) = sync_channel::<Request>(1);

    thread::scope(|scope| {
        // The producer handles only interpreter IDs, integers and reply channels.
        let producer = scope.spawn(move || -> Result<(), String> {
            let request = |interpreter, delta| -> Result<i64, String> {
                let (reply, result) = channel();
                submit
                    .send(Request {
                        interpreter,
                        delta,
                        reply,
                    })
                    .map_err(|_| "owner closed the request queue".to_owned())?;
                result
                    .recv_timeout(Duration::from_secs(10))
                    .map_err(|error| format!("missing handoff reply: {error}"))?
            };

            let (source, destination, snapshot) = if let Some(stale) = previous_id {
                assert_eq!(
                    request(stale, Some(100)),
                    Err(format!("unknown interpreter {stale}")),
                    "a stale request reached a live interpreter"
                );
                let saved = request(survivor_id, None)?;
                assert_eq!(saved, 42, "the survivor lost its list");
                (survivor_id, first_id, saved)
            } else {
                let saved = request(first_id, Some(-1))?;
                assert_eq!(saved, -1, "the first append must run exactly once");
                (first_id, survivor_id, saved)
            };
            assert_eq!(
                request(destination, None)?,
                0,
                "destination must start empty"
            );
            assert_eq!(request(destination, Some(snapshot))?, snapshot);
            assert_eq!(request(destination, Some(43))?, snapshot + 43);
            assert_eq!(
                request(source, None)?,
                snapshot,
                "destination changed its source"
            );
            Ok(())
        });

        // All Python calls stay on the OS thread that created both interpreters.
        for job in jobs {
            let result = if job.interpreter == first_id {
                first.call_integer(c"handoff_total", job.delta)
            } else if job.interpreter == survivor_id {
                survivor.call_integer(c"handoff_total", job.delta)
            } else {
                Err(format!("unknown interpreter {}", job.interpreter))
            };
            let _ = job.reply.send(result);
        }
        producer.join().expect("handoff producer panicked")
    })?;
    Ok(first_id)
}
