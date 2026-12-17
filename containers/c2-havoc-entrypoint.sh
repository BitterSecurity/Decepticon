#!/bin/bash
set -euo pipefail

profile=/opt/havoc/profiles/havoc.yaotl
password_file=${HAVOC_OPERATOR_PASSWORD_FILE:-/run/secrets/havoc_operator_password}

if [ ! -f "$profile" ]; then
    if [ ! -f "$password_file" ] || [ ! -r "$password_file" ]; then
        echo '[c2-havoc] Supply a readable HAVOC_OPERATOR_PASSWORD_FILE before first start.' >&2
        exit 1
    fi
    password=$(cat "$password_file")
    if [[ ! "$password" =~ ^[A-Za-z0-9._@#%+=]{20,128}$ ]]; then
        echo '[c2-havoc] Operator password must be 20-128 characters from the documented safe character set.' >&2
        exit 1
    fi
    umask 077
    profile_temp=$(mktemp /opt/havoc/profiles/.havoc.yaotl.XXXXXX)
    trap 'rm -f "$profile_temp"' EXIT
    cat > "$profile_temp" <<PROFILE
Teamserver {
    Host = "0.0.0.0"
    Port = 40056

    Build {
        Compiler64 = "/usr/bin/x86_64-w64-mingw32-gcc"
        Compiler86 = "/usr/bin/i686-w64-mingw32-gcc"
        Nasm = "/usr/bin/nasm"
    }
}

Operators {
    user "decepticon" {
        Password = "$password"
    }
}

Demon {
    Sleep = 2
    Jitter = 15
    TrustXForwardedFor = false

    Injection {
        Spawn64 = "C:\\\\Windows\\\\System32\\\\notepad.exe"
        Spawn32 = "C:\\\\Windows\\\\SysWOW64\\\\notepad.exe"
    }
}
PROFILE
    unset password
    mv -n "$profile_temp" "$profile"
    rm -f "$profile_temp"
    trap - EXIT
    echo '[c2-havoc] Created private operator profile.'
fi

exec /opt/havoc/teamserver server --profile "$profile" "$@"
