use std::{
    fs::File,
    io::{self, Read, Write},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    process::{Child, Command, Stdio},
    ptr::{null, null_mut},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_NO_MORE_FILES, INVALID_HANDLE_VALUE},
    System::{
        Diagnostics::ToolHelp::{
            CreateToolhelp32Snapshot, TH32CS_SNAPTHREAD, THREADENTRY32, Thread32First, Thread32Next,
        },
        IO::CancelSynchronousIo,
        JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
            SetInformationJobObject,
        },
        Pipes::CreatePipe,
        Threading::{
            CREATE_NO_WINDOW, CREATE_SUSPENDED, GetCurrentProcess, GetProcessIdOfThread,
            OpenThread, ResumeThread, THREAD_QUERY_LIMITED_INFORMATION, THREAD_SUSPEND_RESUME,
        },
    },
};

pub struct Job(OwnedHandle);

impl Job {
    fn new() -> io::Result<Self> {
        // SAFETY: A null name and attributes create a private, non-inheritable job.
        let handle = unsafe { CreateJobObjectW(null(), null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: The successful call returned a new owned handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(handle) };
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: The job and correctly sized limit structure are live for this call.
        if unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(handle))
    }

    fn start(&self, child: &Child) -> io::Result<()> {
        // SAFETY: These owned handles refer to the job and the suspended child.
        if unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), child.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        resume(child.id())
    }
}

/// Keep Command's executable, argument and environment handling. The stable
/// std API closes the initial thread handle after spawn. Before the child can
/// run, find its single thread in the OS snapshot and resume it within the job.
fn resume(pid: u32) -> io::Result<()> {
    // SAFETY: The snapshot contains all threads and returns an owned handle.
    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: The successful snapshot call returned an owned handle.
    let snapshot = unsafe { OwnedHandle::from_raw_handle(snapshot) };
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut primary = None;
    // SAFETY: The snapshot is live and the entry has its required size.
    let mut found = unsafe { Thread32First(snapshot.as_raw_handle(), &mut entry) };
    while found != 0 {
        if entry.th32OwnerProcessID == pid && primary.replace(entry.th32ThreadID).is_some() {
            return Err(io::Error::other("suspended host has more than one thread"));
        }
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        // SAFETY: Same initialized allocation and snapshot as Thread32First.
        found = unsafe { Thread32Next(snapshot.as_raw_handle(), &mut entry) };
    }
    let error = io::Error::last_os_error();
    if error.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(error);
    }
    let primary =
        primary.ok_or_else(|| io::Error::other("suspended host has no initial thread"))?;
    // SAFETY: The child process handle is still held by the caller. Check
    // thread ownership again before acting on a numeric thread ID.
    unsafe {
        let thread = OpenThread(
            THREAD_SUSPEND_RESUME | THREAD_QUERY_LIMITED_INFORMATION,
            0,
            primary,
        );
        if thread.is_null() {
            return Err(io::Error::last_os_error());
        }
        let thread = OwnedHandle::from_raw_handle(thread);
        if GetProcessIdOfThread(thread.as_raw_handle()) != pid {
            return Err(io::Error::other(
                "suspended host thread no longer belongs to the host",
            ));
        }
        match ResumeThread(thread.as_raw_handle()) {
            1 => Ok(()),
            u32::MAX => Err(io::Error::last_os_error()),
            _ => Err(io::Error::other("unexpected suspend count for host thread")),
        }
    }
}

fn pipe() -> io::Result<(File, File)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: Attributes are null so neither handle is inherited directly.
    // Command duplicates just the child-side ends into its stdio.
    unsafe {
        if CreatePipe(&mut read, &mut write, null(), 64 * 1024) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok((File::from_raw_handle(read), File::from_raw_handle(write)))
    }
}

/// Puts AED in a job of its own that ends every member when AED's last
/// handle to it closes, as AED exits. Windows creates a job member's child
/// inside the same job, so each host belongs to it from creation, before
/// its own job can be assigned. If AED dies between the two, the host
/// still ends with AED instead of staying suspended. Nested jobs need
/// Windows 8; where joining fails, hosts keep their own job only.
fn join_owner_job() {
    static OWNER: OnceLock<Option<Job>> = OnceLock::new();
    OWNER.get_or_init(|| {
        let job = Job::new().ok()?;
        // SAFETY: The job handle is live and the pseudo-handle names this process.
        let joined =
            unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), GetCurrentProcess()) } != 0;
        joined.then_some(job)
    });
}

pub fn spawn(command: &mut Command) -> io::Result<(Child, Job, File, File)> {
    join_owner_job();
    let job = Job::new()?;
    let (child_in, stdin) = pipe()?;
    let (stdout, child_out) = pipe()?;
    let child = command
        .creation_flags(CREATE_SUSPENDED | CREATE_NO_WINDOW)
        .stdin(Stdio::from(child_in))
        .stdout(Stdio::from(child_out))
        .stderr(Stdio::null())
        .spawn();
    // Command itself owns copies of the child-side handles until dropped.
    let mut child = child?;
    if let Err(error) = job.start(&child) {
        let _ = child.kill();
        let _ = child.wait();
        return Err(io::Error::other(format!(
            "start host in its Windows job: {error}"
        )));
    }
    Ok((child, job, stdin, stdout))
}

pub struct Io {
    file: File,
    cancelled: Arc<AtomicBool>,
}

impl Io {
    pub fn new(file: File, cancelled: Arc<AtomicBool>) -> Self {
        Self { file, cancelled }
    }

    fn check(&self) -> io::Result<()> {
        if self.cancelled.load(Ordering::Relaxed) {
            return Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "protocol I/O cancelled",
            ));
        }
        Ok(())
    }
}

impl Read for Io {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.check()?;
        self.file.read(buffer)
    }
}

impl Write for Io {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        self.check()?;
        self.file.write(buffer)
    }

    fn flush(&mut self) -> io::Result<()> {
        // Anonymous pipes are unbuffered on the AED side. FlushFileBuffers
        // would wait for the tool to consume every byte.
        Ok(())
    }
}

pub fn finish_workers(workers: &mut Vec<JoinHandle<()>>) {
    let deadline = Instant::now() + Duration::from_millis(250);
    while workers.iter().any(|worker| !worker.is_finished()) && Instant::now() < deadline {
        for worker in workers.iter() {
            // SAFETY: The join handle keeps the Windows thread handle alive.
            // Retry to cover a worker entering the OS just as cancellation began.
            unsafe { CancelSynchronousIo(worker.as_raw_handle()) };
        }
        thread::sleep(Duration::from_millis(5));
    }
    for worker in workers.drain(..).filter(JoinHandle::is_finished) {
        let _ = worker.join();
    }
}
