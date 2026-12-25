//! Taking a plugin process's rights away, so that even a hole in Luau leads nowhere.
//!
//! - **Windows:** Hermes starts the process with a restricted token ([`windows::spawn`]): it can
//!   open only what everyone on the computer may read, so nothing in the person's folders. Its
//!   job lets it start nothing. The process then forbids itself new code and child processes.
//! - **Linux:** the process allows itself only the system calls it needs to compute, and to read
//!   and write what is open already. It can't open files, connect, or start anything.

/// Called first thing in the process; without it nothing of the plugin may run.
pub fn down() -> std::io::Result<()> {
    #[cfg(windows)]
    return windows::down();
    #[cfg(all(
        target_os = "linux",
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    return linux::down();
    #[cfg(not(any(
        windows,
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        )
    )))]
    Err(std::io::Error::other(
        "plugins are not available on this system",
    ))
}

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
#[allow(unsafe_code)]
mod linux {
    use std::io;

    // From the C library, which is there anyway.
    unsafe extern "C" {
        fn prctl(option: i32, ...) -> i32;
        fn syscall(number: i64, ...) -> i64;
    }

    const PR_SET_DUMPABLE: i32 = 4;
    const PR_SET_SECCOMP: i32 = 22;
    const PR_SET_NO_NEW_PRIVS: i32 = 38;
    const SECCOMP_MODE_FILTER: usize = 2;
    const CLOSE_RANGE: i64 = 436;

    #[cfg(target_arch = "x86_64")]
    mod calls {
        pub const ARCH: u32 = 0xc000_003e;
        pub const MMAP: u32 = 9;
        pub const MPROTECT: u32 = 10;
        pub const CLONE: u32 = 56;
        pub const CLONE3: u32 = 435;
        /// read, write, close, fstat, poll, lseek, munmap, brk, rt_sigaction, rt_sigprocmask,
        /// rt_sigreturn, readv, writev, sched_yield, mremap, madvise, nanosleep, getpid, exit,
        /// gettimeofday, sigaltstack, gettid, futex, sched_getaffinity, restart_syscall,
        /// clock_gettime, clock_nanosleep, exit_group, set_robust_list, getrandom, membarrier,
        /// rseq.
        pub const FINE: &[u32] = &[
            0, 1, 3, 5, 7, 8, 11, 12, 13, 14, 15, 19, 20, 24, 25, 28, 35, 39, 60, 96, 131, 186,
            202, 204, 219, 228, 230, 231, 273, 318, 324, 334,
        ];
    }

    #[cfg(target_arch = "aarch64")]
    mod calls {
        pub const ARCH: u32 = 0xc000_00b7;
        pub const MMAP: u32 = 222;
        pub const MPROTECT: u32 = 226;
        pub const CLONE: u32 = 220;
        pub const CLONE3: u32 = 435;
        /// The same as on x86-64, with ppoll for poll.
        pub const FINE: &[u32] = &[
            57, 62, 63, 64, 65, 66, 73, 80, 93, 94, 98, 99, 101, 113, 115, 123, 124, 128, 132, 134,
            135, 139, 169, 172, 178, 214, 215, 216, 233, 278, 283, 293,
        ];
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Step {
        code: u16,
        yes: u8,
        no: u8,
        k: u32,
    }

    #[repr(C)]
    struct Program {
        len: u16,
        steps: *const Step,
    }

    const LOAD: u16 = 0x20;
    const EQUAL: u16 = 0x15;
    const ANY_BIT: u16 = 0x45;
    const RETURN: u16 = 0x06;
    const ALLOW: u32 = 0x7fff_0000;
    const KILL: u32 = 0x8000_0000;
    const REFUSE: u32 = 0x0005_0000;
    const EPERM: u32 = 1;
    const ENOSYS: u32 = 38;
    const PROT_EXEC: u32 = 4;
    const CLONE_THREAD: u32 = 0x0001_0000;

    fn filter() -> Vec<Step> {
        let step = |code, yes, no, k| Step { code, yes, no, k };
        let end = |k| step(RETURN, 0, 0, k);
        let mut out = vec![
            step(LOAD, 0, 0, 4),
            step(EQUAL, 1, 0, calls::ARCH),
            end(KILL),
            step(LOAD, 0, 0, 0),
        ];
        // The C library starts threads with clone when clone3 is not there, and only clone's
        // flags can be looked at.
        out.extend([step(EQUAL, 0, 1, calls::CLONE3), end(REFUSE | ENOSYS)]);
        // Memory yes, but none that can be executed (the third argument is the protection).
        for call in [calls::MMAP, calls::MPROTECT] {
            out.extend([
                step(EQUAL, 0, 4, call),
                step(LOAD, 0, 0, 32),
                step(ANY_BIT, 0, 1, PROT_EXEC),
                end(REFUSE | EPERM),
                end(ALLOW),
            ]);
        }
        // Threads yes, processes no.
        out.extend([
            step(EQUAL, 0, 4, calls::CLONE),
            step(LOAD, 0, 0, 16),
            step(ANY_BIT, 1, 0, CLONE_THREAD),
            end(REFUSE | EPERM),
            end(ALLOW),
        ]);
        for &call in calls::FINE {
            out.extend([step(EQUAL, 0, 1, call), end(ALLOW)]);
        }
        out.push(end(REFUSE | EPERM));
        out
    }

    pub fn down() -> io::Result<()> {
        let steps = filter();
        let program = Program {
            len: steps.len() as u16,
            steps: steps.as_ptr(),
        };
        let check = |result: i32| match result {
            0 => Ok(()),
            _ => Err(io::Error::last_os_error()),
        };
        // SAFETY: plain system calls; `program` and `steps` live until the last one returns,
        // and the kernel copies them.
        unsafe {
            // Whatever else was open when Hermes started this; an old kernel without the call
            // leaves nothing open either, since everything here is opened close-on-exec.
            syscall(CLOSE_RANGE, 3usize, u32::MAX as usize, 0usize);
            // Other programs of this person can't look into it.
            check(prctl(PR_SET_DUMPABLE, 0usize, 0usize, 0usize, 0usize))?;
            check(prctl(PR_SET_NO_NEW_PRIVS, 1usize, 0usize, 0usize, 0usize))?;
            check(prctl(
                PR_SET_SECCOMP,
                SECCOMP_MODE_FILTER,
                &raw const program,
                0usize,
                0usize,
            ))
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
pub mod windows {
    use std::ffi::{OsStr, OsString, c_void};
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::io::{AsRawHandle as _, FromRawHandle as _, OwnedHandle};
    use std::path::Path;

    use ::windows::Win32::Foundation::{HANDLE, HANDLE_FLAG_INHERIT, SetHandleInformation};
    use ::windows::Win32::Security::{
        ACL, ACL_REVISION, AddAccessAllowedAce, CREATE_RESTRICTED_TOKEN_FLAGS,
        CreateRestrictedToken, CreateWellKnownSid, DISABLE_MAX_PRIVILEGE, GetLengthSid,
        GetTokenInformation, InitializeAcl, PSID, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE,
        SID_AND_ATTRIBUTES, SetTokenInformation, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY,
        TOKEN_DEFAULT_DACL, TOKEN_DUPLICATE, TOKEN_GROUPS, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
        TOKEN_USER, TokenDefaultDacl, TokenIntegrityLevel, TokenLogonSid, TokenUser,
        WELL_KNOWN_SID_TYPE, WinBuiltinUsersSid, WinLowLabelSid, WinRestrictedCodeSid, WinWorldSid,
    };
    use ::windows::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_ACTIVE_PROCESS,
        JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        JOB_OBJECT_LIMIT_PROCESS_MEMORY, JOB_OBJECT_UILIMIT_DESKTOP,
        JOB_OBJECT_UILIMIT_DISPLAYSETTINGS, JOB_OBJECT_UILIMIT_EXITWINDOWS,
        JOB_OBJECT_UILIMIT_GLOBALATOMS, JOB_OBJECT_UILIMIT_HANDLES,
        JOB_OBJECT_UILIMIT_READCLIPBOARD, JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS,
        JOB_OBJECT_UILIMIT_WRITECLIPBOARD, JOBOBJECT_BASIC_UI_RESTRICTIONS,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectBasicUIRestrictions,
        JobObjectExtendedLimitInformation, SetInformationJobObject, TerminateJobObject,
    };
    use ::windows::Win32::System::Pipes::CreatePipe;
    use ::windows::Win32::System::Threading::{
        CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, CreateProcessAsUserW,
        DeleteProcThreadAttributeList, EXTENDED_STARTUPINFO_PRESENT, GetCurrentProcess,
        InitializeProcThreadAttributeList, LPPROC_THREAD_ATTRIBUTE_LIST, OpenProcessToken,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROCESS_INFORMATION, PROCESS_MITIGATION_POLICY,
        ProcessChildProcessPolicy, ProcessDynamicCodePolicy, ProcessExtensionPointDisablePolicy,
        ProcessImageLoadPolicy, ResumeThread, STARTF_USESTDHANDLES, STARTUPINFOEXW,
        SetProcessMitigationPolicy, UpdateProcThreadAttribute,
    };
    use ::windows::core::{BOOL, Free as _, PCWSTR, PWSTR};

    /// With Hermes' own program in it, which is far bigger than what a plugin needs.
    const PROCESS_MEMORY: usize = 256 * 1024 * 1024;

    fn owned(handle: HANDLE) -> OwnedHandle {
        // SAFETY: only for handles just made for us, which nothing else closes.
        unsafe { OwnedHandle::from_raw_handle(handle.0) }
    }

    fn raw(handle: &OwnedHandle) -> HANDLE {
        HANDLE(handle.as_raw_handle())
    }

    /// A process and the job that holds it: dropping it ends the process.
    pub struct Locked {
        job: OwnedHandle,
        pub input: Option<File>,
        pub output: Option<File>,
    }

    impl Locked {
        pub fn kill(&self) {
            // SAFETY: our own job.
            let _ = unsafe { TerminateJobObject(raw(&self.job), 1) };
        }
    }

    struct Sid([u8; SECURITY_MAX_SID_SIZE as usize]);

    impl Sid {
        fn known(kind: WELL_KNOWN_SID_TYPE) -> io::Result<Sid> {
            let mut sid = Sid([0; SECURITY_MAX_SID_SIZE as usize]);
            let mut size = SECURITY_MAX_SID_SIZE;
            let to = PSID(sid.0.as_mut_ptr().cast());
            // SAFETY: the buffer is as large as any SID gets, and `size` says so.
            unsafe { CreateWellKnownSid(kind, None, Some(to), &mut size) }?;
            Ok(sid)
        }

        fn as_psid(&self) -> PSID {
            PSID(self.0.as_ptr().cast_mut().cast())
        }
    }

    /// One kind of information about a token, in a buffer aligned for any of its structures.
    fn token_info(
        token: HANDLE,
        kind: ::windows::Win32::Security::TOKEN_INFORMATION_CLASS,
    ) -> io::Result<Vec<u64>> {
        let mut size = 0;
        // SAFETY: the first call only asks for the size; the second gets a buffer of it.
        unsafe {
            let _ = GetTokenInformation(token, kind, None, 0, &mut size);
            let mut buffer = vec![0u64; (size as usize).div_ceil(8).max(1)];
            GetTokenInformation(
                token,
                kind,
                Some(buffer.as_mut_ptr().cast()),
                (buffer.len() * 8) as u32,
                &mut size,
            )?;
            Ok(buffer)
        }
    }

    /// This person's token, but only for what everyone may do as well.
    fn restricted_token() -> io::Result<OwnedHandle> {
        // SAFETY: every pointer is to something that lives until the end of this function, and
        // the structures are filled as documented.
        unsafe {
            let mut own = HANDLE::default();
            OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_DEFAULT,
                &mut own,
            )?;
            let own = owned(own);
            let user = token_info(raw(&own), TokenUser)?;
            let user = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
            let everyone = Sid::known(WinWorldSid)?;
            let users = Sid::known(WinBuiltinUsersSid)?;
            let restricted = Sid::known(WinRestrictedCodeSid)?;
            // Of this sign-in: the desktop is open to it, and Windows' own libraries give up
            // without a desktop. No file is.
            let logon = token_info(raw(&own), TokenLogonSid)?;
            let logon = (*logon.as_ptr().cast::<TOKEN_GROUPS>()).Groups[0].Sid;
            // Both the person and one of these have to be allowed to open a thing.
            let only = [
                everyone.as_psid(),
                users.as_psid(),
                restricted.as_psid(),
                logon,
            ]
            .map(|sid| SID_AND_ATTRIBUTES {
                Sid: sid,
                Attributes: 0,
            });
            let mut token = HANDLE::default();
            CreateRestrictedToken(
                raw(&own),
                CREATE_RESTRICTED_TOKEN_FLAGS(DISABLE_MAX_PRIVILEGE.0),
                None,
                None,
                Some(&only),
                &mut token,
            )?;
            let token = owned(token);
            // What the process makes for itself, such as its threads, it can also open.
            let mut acl = [0u64; 64];
            let list = acl.as_mut_ptr().cast::<ACL>();
            InitializeAcl(list, size_of_val(&acl) as u32, ACL_REVISION)?;
            const EVERYTHING: u32 = 0x1000_0000;
            for sid in [user, restricted.as_psid()] {
                AddAccessAllowedAce(list, ACL_REVISION, EVERYTHING, sid)?;
            }
            let dacl = TOKEN_DEFAULT_DACL { DefaultDacl: list };
            SetTokenInformation(
                raw(&token),
                TokenDefaultDacl,
                (&raw const dacl).cast(),
                size_of_val(&dacl) as u32,
            )?;
            // It can't write to anything of ordinary programs, nor send their windows input.
            let low = Sid::known(WinLowLabelSid)?;
            const SE_GROUP_INTEGRITY: u32 = 0x20;
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: low.as_psid(),
                    Attributes: SE_GROUP_INTEGRITY,
                },
            };
            SetTokenInformation(
                raw(&token),
                TokenIntegrityLevel,
                (&raw const label).cast(),
                size_of_val(&label) as u32 + GetLengthSid(low.as_psid()),
            )?;
            Ok(token)
        }
    }

    fn job() -> io::Result<OwnedHandle> {
        // SAFETY: the structures are plain data of the size that is passed along.
        unsafe {
            let job = owned(CreateJobObjectW(None, PCWSTR::null())?);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
            limits.ProcessMemoryLimit = PROCESS_MEMORY;
            SetInformationJobObject(
                raw(&job),
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            )?;
            let ui = JOBOBJECT_BASIC_UI_RESTRICTIONS {
                UIRestrictionsClass: JOB_OBJECT_UILIMIT_DESKTOP
                    | JOB_OBJECT_UILIMIT_DISPLAYSETTINGS
                    | JOB_OBJECT_UILIMIT_EXITWINDOWS
                    | JOB_OBJECT_UILIMIT_GLOBALATOMS
                    | JOB_OBJECT_UILIMIT_HANDLES
                    | JOB_OBJECT_UILIMIT_READCLIPBOARD
                    | JOB_OBJECT_UILIMIT_SYSTEMPARAMETERS
                    | JOB_OBJECT_UILIMIT_WRITECLIPBOARD,
            };
            SetInformationJobObject(
                raw(&job),
                JobObjectBasicUIRestrictions,
                (&raw const ui).cast(),
                size_of_val(&ui) as u32,
            )?;
            Ok(job)
        }
    }

    /// A pipe; the end the process gets can be inherited.
    fn pipe(child_reads: bool) -> io::Result<(OwnedHandle, OwnedHandle)> {
        let (mut read, mut write) = (HANDLE::default(), HANDLE::default());
        let attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: std::ptr::null_mut(),
            bInheritHandle: BOOL(1),
        };
        // SAFETY: both handles are written before they are read.
        unsafe { CreatePipe(&mut read, &mut write, Some(&attributes), 0) }?;
        let (read, write) = (owned(read), owned(write));
        let (theirs, ours) = if child_reads {
            (read, write)
        } else {
            (write, read)
        };
        // SAFETY: our own handle.
        unsafe { SetHandleInformation(raw(&ours), HANDLE_FLAG_INHERIT.0, Default::default()) }?;
        Ok((theirs, ours))
    }

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    /// Starts `exe` locked in, with `flags` as its arguments (words without spaces or quotes).
    pub fn spawn(exe: &Path, flags: &[&str]) -> io::Result<Locked> {
        let token = restricted_token()?;
        let job = job()?;
        let (child_in, input) = pipe(true)?;
        let (child_out, output) = pipe(false)?;
        let mut line = OsString::from("\"");
        line.push(exe);
        line.push("\"");
        for flag in flags {
            line.push(" ");
            line.push(flag);
        }
        let mut line = wide(&line);
        let program = wide(exe.as_os_str());
        // Nothing of Hermes' own environment, which could name folders or hold secrets.
        let root = std::env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into());
        let mut environment = OsString::from("SystemRoot=");
        environment.push(&root);
        let mut environment = wide(&environment);
        environment.push(0);
        let folder = wide(&root);

        let handles = [raw(&child_in), raw(&child_out)];
        // SAFETY: the attribute list lives in `list` and points to `handles`; both outlive the
        // process's creation. The new process's handles are taken over right away.
        unsafe {
            let mut size = 0;
            let _ = InitializeProcThreadAttributeList(None, 1, None, &mut size);
            let mut list = vec![0u64; size.div_ceil(8)];
            let attributes = LPPROC_THREAD_ATTRIBUTE_LIST(list.as_mut_ptr().cast::<c_void>());
            InitializeProcThreadAttributeList(Some(attributes), 1, None, &mut size)?;
            // Only these two handles are inherited, whatever else is inheritable in Hermes.
            let listed = UpdateProcThreadAttribute(
                attributes,
                0,
                PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                Some(handles.as_ptr().cast()),
                size_of_val(&handles),
                None,
                None,
            );
            let mut start = STARTUPINFOEXW::default();
            start.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            start.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            start.StartupInfo.hStdInput = handles[0];
            start.StartupInfo.hStdOutput = handles[1];
            start.lpAttributeList = attributes;
            let mut made = PROCESS_INFORMATION::default();
            let result = listed.and_then(|()| {
                CreateProcessAsUserW(
                    Some(raw(&token)),
                    PCWSTR(program.as_ptr()),
                    Some(PWSTR(line.as_mut_ptr())),
                    None,
                    None,
                    true,
                    CREATE_SUSPENDED
                        | CREATE_NO_WINDOW
                        | CREATE_UNICODE_ENVIRONMENT
                        | EXTENDED_STARTUPINFO_PRESENT,
                    Some(environment.as_ptr().cast()),
                    PCWSTR(folder.as_ptr()),
                    &start.StartupInfo,
                    &mut made,
                )
            });
            DeleteProcThreadAttributeList(attributes);
            result?;
            let process = owned(made.hProcess);
            let mut thread = made.hThread;
            let held = AssignProcessToJobObject(raw(&job), raw(&process));
            if held.is_ok() {
                ResumeThread(thread);
            } else {
                let _ = ::windows::Win32::System::Threading::TerminateProcess(raw(&process), 1);
            }
            thread.free();
            held?;
            Ok(Locked {
                job,
                input: Some(File::from(input)),
                output: Some(File::from(output)),
            })
        }
    }

    pub fn down() -> io::Result<()> {
        // SAFETY: each policy is a set of flags in 4 bytes, as documented.
        unsafe {
            let mut own = HANDLE::default();
            OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut own)?;
            let own = owned(own);
            ::windows::Win32::Security::IsTokenRestricted(raw(&own))
                .map_err(|_| io::Error::other("it was not started by Hermes"))?;
            let forbid = |policy: PROCESS_MITIGATION_POLICY, flags: u32| {
                SetProcessMitigationPolicy(policy, (&raw const flags).cast(), 4)
            };
            forbid(ProcessDynamicCodePolicy, 1)?;
            forbid(ProcessChildProcessPolicy, 1)?;
            forbid(ProcessExtensionPointDisablePolicy, 1)?;
            // No libraries from the network, or from places anyone can write to.
            forbid(ProcessImageLoadPolicy, 0b11)?;
        }
        Ok(())
    }
}
