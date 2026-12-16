pub(super) struct WakeHandle {
    pipe: [libc::c_int; 2],
}

impl WakeHandle {
    pub(super) fn new() -> Self {
        let mut descriptors = [-1; 2];
        // SAFETY: `descriptors` points to a valid two-element `c_int` array for `pipe(2)`.
        let rc = unsafe { libc::pipe(descriptors.as_mut_ptr()) };
        assert_eq!(rc, 0, "audio control pipe");
        for descriptor in descriptors {
            // SAFETY: Each descriptor was just created by a successful `pipe(2)` call.
            unsafe {
                assert_ne!(
                    libc::fcntl(descriptor, libc::F_SETFL, libc::O_NONBLOCK),
                    -1,
                    "audio control pipe nonblock"
                );
                assert_ne!(
                    libc::fcntl(descriptor, libc::F_SETFD, libc::FD_CLOEXEC),
                    -1,
                    "audio control pipe cloexec"
                );
            }
        }
        Self { pipe: descriptors }
    }

    /// Nonblocking single-byte write; `EAGAIN` means a wake byte is already queued.
    pub(super) fn signal(&self) {
        let byte = 1_u8;
        // SAFETY: `self.pipe[1]` is an open nonblocking write fd and `&byte` is valid for 1 byte.
        unsafe {
            let _ = libc::write(self.pipe[1], std::ptr::from_ref(&byte).cast(), 1);
        }
    }

    pub(super) fn reset(&self) {}

    pub(super) fn readiness_fd(&self) -> libc::c_int {
        self.pipe[0]
    }

    pub(super) fn consume_readiness(&self) {
        let mut bytes = [0_u8; 64];
        // SAFETY: `self.pipe[0]` is a valid nonblocking read fd and `bytes` is a valid buffer.
        while unsafe { libc::read(self.pipe[0], bytes.as_mut_ptr().cast(), bytes.len()) } > 0 {}
    }
}

impl Drop for WakeHandle {
    fn drop(&mut self) {
        for descriptor in self.pipe {
            // SAFETY: Both pipe descriptors were opened by `pipe(2)` and are closed once on drop.
            unsafe {
                let _ = libc::close(descriptor);
            }
        }
    }
}
