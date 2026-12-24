//! Ties the life of a process to that of this one on Windows, where a process
//! cannot see that its parent has ended.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::process::Child;

use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject,
};

/// Windows ends the processes in it when its last handle is closed, which it
/// also does for a process that is killed.
pub(crate) struct Job(OwnedHandle);

impl Job {
    // [spec:frosh:req:cli.dev-shutdown+1]
    pub(crate) fn holding(child: &Child) -> io::Result<Self> {
        // SAFETY: both arguments may be null, and the job then has no name. Child
        // processes do not inherit the handle, or they would keep the job open.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the handle is valid, and nothing else closes it.
        let job = Self(unsafe { OwnedHandle::from_raw_handle(job) });

        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `limits` is what this class of information consists of, and the
        // length is its own.
        let is_limited = unsafe {
            SetInformationJobObject(
                job.0.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                std::ptr::from_ref(&limits).cast(),
                size_of_val(&limits) as u32,
            )
        };
        // SAFETY: `child` keeps its handle open for the call.
        let is_assigned = is_limited != 0
            && unsafe { AssignProcessToJobObject(job.0.as_raw_handle(), child.as_raw_handle()) }
                != 0;
        match is_assigned {
            true => Ok(job),
            false => Err(io::Error::last_os_error()),
        }
    }
}
