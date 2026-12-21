//! OS-user authenticated local HTTP transport for Work operations.

#[cfg(target_os = "linux")]
mod linux {
    use std::{
        io,
        os::unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt},
        },
        path::{Path, PathBuf},
    };

    use axum::serve::Listener;
    use sha2::{Digest, Sha256};
    use tokio::net::{UnixListener, UnixStream, unix::SocketAddr};

    pub struct LocalListener {
        listener: UnixListener,
        path: PathBuf,
        uid: u32,
        device: u64,
        inode: u64,
    }

    impl LocalListener {
        pub async fn bind(home: &Path) -> io::Result<Self> {
            let path = endpoint(home)?;
            let uid = rustix::process::geteuid().as_raw();
            match std::fs::symlink_metadata(&path) {
                Ok(existing) => {
                    if !existing.file_type().is_socket() || existing.uid() != uid {
                        return Err(io::Error::new(
                            io::ErrorKind::PermissionDenied,
                            "unsafe socket path",
                        ));
                    }
                    if UnixStream::connect(&path).await.is_ok() {
                        return Err(io::Error::new(
                            io::ErrorKind::AddrInUse,
                            "work service already listening",
                        ));
                    }
                    std::fs::remove_file(&path)?;
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
            let listener = UnixListener::bind(&path)?;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
            let socket = std::fs::symlink_metadata(&path)?;
            if !socket.file_type().is_socket() || socket.uid() != uid {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "unsafe bound socket",
                ));
            }
            Ok(Self {
                listener,
                path,
                uid,
                device: socket.dev(),
                inode: socket.ino(),
            })
        }
    }

    pub fn endpoint(home: &Path) -> io::Result<PathBuf> {
        let uid = rustix::process::geteuid().as_raw();
        let directory = runtime_directory(uid)?;
        let canonical = home.canonicalize()?;
        let digest = Sha256::digest(canonical.as_os_str().as_bytes());
        let hash = data_encoding::HEXLOWER.encode(&digest);
        Ok(directory.join(format!("decepticon-work-{}.sock", &hash[..32])))
    }

    fn runtime_directory(uid: u32) -> io::Result<PathBuf> {
        if let Ok(base) = std::fs::symlink_metadata("/run/user")
            && base.is_dir()
            && base.uid() == 0
            && base.permissions().mode() & 0o022 == 0
        {
            let directory = PathBuf::from(format!("/run/user/{uid}"));
            if private_directory(&directory, uid).is_ok() {
                return Ok(directory);
            }
        }
        let temporary = std::fs::symlink_metadata("/tmp")?;
        if !temporary.is_dir()
            || temporary.uid() != 0
            || temporary.permissions().mode() & 0o1000 == 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe runtime root",
            ));
        }
        let directory = PathBuf::from(format!("/tmp/decepticon-work-{uid}"));
        match std::fs::DirBuilder::new().mode(0o700).create(&directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
        private_directory(&directory, uid)?;
        Ok(directory)
    }

    fn private_directory(path: &Path, uid: u32) -> io::Result<()> {
        let metadata = std::fs::symlink_metadata(path)?;
        if !metadata.is_dir() || metadata.uid() != uid || metadata.permissions().mode() & 0o077 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "unsafe socket directory",
            ));
        }
        Ok(())
    }

    impl Drop for LocalListener {
        fn drop(&mut self) {
            if let Ok(current) = std::fs::symlink_metadata(&self.path)
                && current.file_type().is_socket()
                && current.dev() == self.device
                && current.ino() == self.inode
            {
                let _ = std::fs::remove_file(&self.path);
            }
        }
    }

    impl Listener for LocalListener {
        type Io = UnixStream;
        type Addr = SocketAddr;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            loop {
                match self.listener.accept().await {
                    Ok((stream, address)) => match stream.peer_cred() {
                        Ok(peer) if peer.uid() == self.uid => return (stream, address),
                        _ => continue,
                    },
                    Err(error) => {
                        eprintln!("local work accept error: {error}");
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                }
            }
        }

        fn local_addr(&self) -> io::Result<Self::Addr> {
            self.listener.local_addr()
        }
    }

    pub use LocalListener as PlatformListener;
}

#[cfg(target_os = "linux")]
pub use linux::PlatformListener as LocalListener;
#[cfg(target_os = "linux")]
pub use linux::endpoint as linux_endpoint;

#[cfg(windows)]
mod windows {
    use std::{ffi::c_void, io, mem::size_of, path::Path, ptr::null_mut};

    use axum::serve::Listener;
    use sha2::{Digest, Sha256};
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use windows_sys::Win32::{
        Foundation::LocalFree,
        Security::{
            Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW,
            SECURITY_ATTRIBUTES,
        },
    };

    use crate::work_store::windows_security::user_sid;

    pub struct LocalListener {
        name: String,
        sid: String,
        waiting: Option<NamedPipeServer>,
    }

    impl LocalListener {
        pub async fn bind(home: &Path) -> io::Result<Self> {
            let sid = user_sid().map_err(io::Error::other)?;
            let name = endpoint_for(home, &sid)?;
            let waiting = create(&name, &sid, true)?;
            Ok(Self {
                name,
                sid,
                waiting: Some(waiting),
            })
        }
    }

    pub fn endpoint(home: &Path) -> io::Result<String> {
        let sid = user_sid().map_err(io::Error::other)?;
        endpoint_for(home, &sid)
    }

    fn endpoint_for(home: &Path, sid: &str) -> io::Result<String> {
        let canonical = home.canonicalize()?;
        let normalized = canonical.as_os_str().to_string_lossy().to_lowercase();
        let digest = Sha256::digest(normalized.as_bytes());
        let hash = data_encoding::HEXLOWER.encode(&digest);
        Ok(format!(r"\\.\pipe\decepticon-work-{}-{}", sid, &hash[..32]))
    }

    fn create(name: &str, sid: &str, first: bool) -> io::Result<NamedPipeServer> {
        let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})");
        let wide = sddl.encode_utf16().chain([0]).collect::<Vec<_>>();
        let mut descriptor = null_mut();
        // SAFETY: the SDDL string is terminated and the output pointer is writable.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let mut options = ServerOptions::new();
        options
            .reject_remote_clients(true)
            .first_pipe_instance(first);
        // SAFETY: attributes and descriptor remain live for the CreateNamedPipeW call.
        let result = unsafe {
            options
                .create_with_security_attributes_raw(name, &mut attributes as *mut _ as *mut c_void)
        };
        // SAFETY: the descriptor is allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(descriptor) };
        result
    }

    impl Listener for LocalListener {
        type Io = NamedPipeServer;
        type Addr = String;

        async fn accept(&mut self) -> (Self::Io, Self::Addr) {
            loop {
                if self.waiting.is_none() {
                    match create(&self.name, &self.sid, false) {
                        Ok(next) => self.waiting = Some(next),
                        Err(error) => {
                            eprintln!("local work pipe create error: {error}");
                            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                            continue;
                        }
                    }
                }
                let waiting = self.waiting.as_mut().expect("pipe instance created");
                if let Err(error) = waiting.connect().await {
                    eprintln!("local work pipe accept error: {error}");
                    self.waiting = None;
                    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    continue;
                }
                let connected = self.waiting.take().expect("connected pipe");
                return (connected, self.name.clone());
            }
        }

        fn local_addr(&self) -> io::Result<Self::Addr> {
            Ok(self.name.clone())
        }
    }

    pub use LocalListener as PlatformListener;
}

#[cfg(windows)]
pub use windows::PlatformListener as LocalListener;
#[cfg(windows)]
pub use windows::endpoint as windows_endpoint;

#[cfg(any(target_os = "linux", windows))]
pub async fn serve_local(
    listener: LocalListener,
    store: crate::work_store::WorkStore,
    intake: Option<crate::work_intake::IntakeEngine>,
    sandbox_image: Option<crate::work_store::PinnedSandboxImage>,
) -> std::io::Result<()> {
    serve_local_with_execution_runtime(
        listener,
        store,
        intake,
        crate::work_service::WorkExecutionRuntime::new(sandbox_image, None),
    )
    .await
}

#[cfg(any(target_os = "linux", windows))]
pub async fn serve_local_with_execution_runtime(
    listener: LocalListener,
    store: crate::work_store::WorkStore,
    intake: Option<crate::work_intake::IntakeEngine>,
    execution: crate::work_service::WorkExecutionRuntime,
) -> std::io::Result<()> {
    axum::serve(
        listener,
        crate::work_service::local_router(store, intake, execution),
    )
    .await
}
