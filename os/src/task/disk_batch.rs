//! Serial boot validation for two audited historical disk ELFs.
use super::{TaskContext, TaskControlBlock, TaskStatus, add_task, schedule};
use crate::{disk, sbi::shutdown, sha256, sync::UPSafeCell};
use alloc::{string::String, sync::Arc, vec};
use core::fmt::Write;
use lazy_static::lazy_static;

struct Case {
    path: &'static str,
    bytes: usize,
    sha256: &'static str,
}

// The matching host manifests are tools/firstcase-fixture.json and
// tools/riscv-secondcase-fixture.json. Only these audited binaries run here.
const CASES: [Case; 2] = [
    Case {
        path: "/musl/basic/write",
        bytes: 57152,
        sha256: "aa0a6577d698fe1e3fa361f19d5f4abf0e944cb639e3cda3f4da380352883fb9",
    },
    Case {
        path: "/musl/basic/getpid",
        bytes: 57024,
        sha256: "1ccbca7716ca6f636c2515acded448b565c73897021a11eb55089ce98e928c38",
    },
];

struct Batch {
    tasks: [Arc<TaskControlBlock>; CASES.len()],
    current: usize,
}

lazy_static! {
    // SAFETY: initialization and dispatch run on the single boot hart.
    static ref BATCH: UPSafeCell<Option<Batch>> = unsafe { UPSafeCell::new(None) };
}

pub(crate) fn start() {
    // EXT4/DMA reads use the large boot stack before the scheduler starts.
    let mut bytes = vec![0u8; 1024 * 1024];
    let tasks = core::array::from_fn(|index| prepare(index, &mut bytes));
    let first = tasks[0].clone();
    *BATCH.exclusive_access() = Some(Batch { tasks, current: 0 });
    println!("#### OS COMP TEST GROUP START basic-musl ####");
    enqueue(first, 0);
}

fn prepare(index: usize, buffer: &mut [u8]) -> Arc<TaskControlBlock> {
    let case = &CASES[index];
    let length = disk::read_file(case.path, buffer).unwrap_or_else(|error| {
        println!("[rv-batch] disk read failed for {}: {}", case.path, error);
        shutdown(true);
    });
    let elf = &buffer[..length];
    let mut digest = String::with_capacity(64);
    for byte in sha256::digest(elf) {
        write!(digest, "{byte:02x}").unwrap();
    }
    if length != case.bytes || digest != case.sha256 {
        println!("[rv-batch] ELF differs from fixture: {}", case.path);
        shutdown(true);
    }
    let task = TaskControlBlock::new_linux_static(elf, case.path, &[]).unwrap_or_else(|error| {
        println!("[rv-batch] ELF rejected for {}: {}", case.path, error);
        shutdown(true);
    });
    assert_eq!(task.getpid(), index + 1);
    println!(
        "[rv-batch] prepared pid={} path={} bytes={} sha256={}",
        task.getpid(),
        case.path,
        length,
        digest
    );
    Arc::new(task)
}

fn enqueue(task: Arc<TaskControlBlock>, index: usize) {
    println!(
        "[rv-batch] running pid={} path={}",
        task.getpid(),
        CASES[index].path
    );
    add_task(task);
}

pub(super) fn exit(task: Arc<TaskControlBlock>, code: i32) -> ! {
    let mut storage = BATCH.exclusive_access();
    let batch = storage.as_mut().expect("disk batch initialized");
    let index = batch.current;
    assert!(Arc::ptr_eq(&task, &batch.tasks[index]));
    {
        let mut inner = task.inner_exclusive_access();
        inner.task_status = TaskStatus::Zombie;
        inner.exit_code = code;
    }
    println!(
        "[rv-batch] exited pid={} path={} code={}",
        task.getpid(),
        CASES[index].path,
        code
    );
    if code != 0 {
        shutdown(true);
    }
    if index + 1 == CASES.len() {
        println!("#### OS COMP TEST GROUP END basic-musl ####");
        println!("[rv-batch] shutdown after {} cases", CASES.len());
        shutdown(false);
    }
    batch.current += 1;
    let next = batch.tasks[batch.current].clone();
    drop(storage);
    // The batch owns both tasks until poweroff, so switching away from the
    // current kernel stack cannot free the stack being used by __switch.
    drop(task);
    enqueue(next, index + 1);
    let mut unused = TaskContext::zero_init();
    // SAFETY: the stack is still allocated and this exited task is never queued.
    unsafe { schedule(&mut unused) };
    unreachable!("exited disk task resumed");
}
