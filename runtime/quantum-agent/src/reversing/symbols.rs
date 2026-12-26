//! Buckets symbol names by security relevance.

use serde::Serialize;
use serde_json::{Value, json};

const DANGEROUS_C: &[&str] = &[
    "strcpy", "strcat", "sprintf", "vsprintf", "gets", "scanf", "memcpy", "alloca", "realpath",
    "tmpnam", "mktemp",
];
const COMMAND_EXEC: &[&str] = &[
    "system",
    "popen",
    "execl",
    "execle",
    "execlp",
    "execv",
    "execve",
    "execvp",
    "posix_spawn",
    "fork",
    "vfork",
    "ShellExecuteA",
    "ShellExecuteW",
    "CreateProcessA",
    "CreateProcessW",
    "WinExec",
    "CreateProcess",
];
const NETWORK: &[&str] = &[
    "socket",
    "connect",
    "bind",
    "listen",
    "accept",
    "recv",
    "send",
    "sendto",
    "recvfrom",
    "getaddrinfo",
    "gethostbyname",
    "inet_pton",
    "WSAStartup",
    "WSASocketA",
    "WSAConnect",
    "curl_easy_init",
    "curl_easy_perform",
];
const CRYPTO: &[&str] = &[
    "EVP_EncryptInit",
    "EVP_DecryptInit",
    "AES_encrypt",
    "DES_encrypt",
    "RAND_bytes",
    "RAND_pseudo_bytes",
    "CryptAcquireContextA",
    "CryptEncrypt",
    "CryptDecrypt",
    "BCryptEncrypt",
    "BCryptDecrypt",
];
const DYNAMIC_CODE: &[&str] = &[
    "dlopen",
    "dlsym",
    "LoadLibraryA",
    "LoadLibraryW",
    "GetProcAddress",
    "VirtualAlloc",
    "VirtualProtect",
    "mprotect",
    "mmap",
    "CreateRemoteThread",
    "NtMapViewOfSection",
    "NtCreateThreadEx",
];
const ANTI_DEBUG: &[&str] = &[
    "IsDebuggerPresent",
    "CheckRemoteDebuggerPresent",
    "NtQueryInformationProcess",
    "NtSetInformationThread",
    "OutputDebugStringA",
    "ptrace",
];
const SANITIZER_PREFIXES: &[&str] = &[
    "__asan_report_load",
    "__asan_init",
    "__ubsan_handle",
    "__sanitizer_cov_trace",
    "__hwasan_init",
    "__msan_init",
    "__tsan_init",
];

#[derive(Clone, Debug, Default, Serialize)]
pub(crate) struct SymbolReport {
    pub(crate) dangerous_c: Vec<String>,
    pub(crate) command_exec: Vec<String>,
    pub(crate) network: Vec<String>,
    pub(crate) crypto: Vec<String>,
    pub(crate) dynamic_code: Vec<String>,
    pub(crate) anti_debug: Vec<String>,
    /// Unlike the other buckets, repeated names stay repeated.
    pub(crate) sanitizers: Vec<String>,
}

impl SymbolReport {
    /// Weighted count of risky symbols; sanitizer hooks lower it.
    pub(crate) fn risk_score(&self) -> usize {
        let score = self.command_exec.len() * 4
            + self.dynamic_code.len() * 3
            + self.dangerous_c.len() * 3
            + self.network.len() * 2
            + self.crypto.len()
            + self.anti_debug.len() * 2;
        score.saturating_sub(self.sanitizers.len() * 2)
    }

    pub(crate) fn to_json(&self) -> Value {
        let mut report = json!(self);
        report["risk_score"] = json!(self.risk_score());
        report
    }
}

pub(crate) fn summarize_symbols(symbols: &[&str]) -> SymbolReport {
    let bucket = |names: &[&str]| {
        let mut found: Vec<_> = names
            .iter()
            .filter(|name| symbols.contains(name))
            .map(ToString::to_string)
            .collect();
        found.sort();
        found
    };
    let mut sanitizers: Vec<_> = symbols
        .iter()
        .filter(|name| {
            SANITIZER_PREFIXES
                .iter()
                .any(|prefix| name.starts_with(prefix))
        })
        .map(ToString::to_string)
        .collect();
    sanitizers.sort();
    SymbolReport {
        dangerous_c: bucket(DANGEROUS_C),
        command_exec: bucket(COMMAND_EXEC),
        network: bucket(NETWORK),
        crypto: bucket(CRYPTO),
        dynamic_code: bucket(DYNAMIC_CODE),
        anti_debug: bucket(ANTI_DEBUG),
        sanitizers,
    }
}
