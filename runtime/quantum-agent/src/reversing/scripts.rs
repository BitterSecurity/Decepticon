//! Ghidra and radare2 script bodies.

/// `{{}}` stays doubled in the emitted script: Python fills this template with
/// `replace`, not `format`.
const GHIDRA_RECON: &str = r#"# Ghidra headless recon script — dumps symbols, xrefs, strings, calls
# Usage:
#   analyzeHeadless /tmp/ghidra_proj proj -import {binary} -postScript {script_name}
#   (requires Ghidra installed; the wrapper can `apt install ghidra` or download)
# @category Decepticon
# @keybinding
# @menupath
# @toolbar

from __future__ import print_function
from ghidra.program.model.symbol import SourceType
from ghidra.program.model.listing import Function

program = currentProgram
print("[+] Program: {{}}".format(program.getName()))
print("[+] Language: {{}}".format(program.getLanguageID()))
print("[+] Image base: 0x{{:x}}".format(program.getImageBase().getOffset()))

# Dump every exported function + call graph neighbors
fm = program.getFunctionManager()
print("[+] Functions: {{}}".format(fm.getFunctionCount()))
for f in fm.getFunctions(True):
    name = f.getName()
    if not f.isThunk() and f.isExternal() is False:
        print("fn {{}} @ {{}}".format(name, f.getEntryPoint()))

# Dump external imports (likely interesting APIs)
st = program.getSymbolTable()
for sym in st.getExternalSymbols():
    print("extern {{}} <- {{}}".format(sym.getName(), sym.getAddress()))

print("[+] Done.")
"#;

const R2_RECON: &str = r#"# radare2 recon script — paste into `r2 -i`
# Usage: r2 -q -i r2_recon.r2 {binary}
aaa
?e === info
i
?e === sections
iS
?e === strings (filtered)
iz~http|sk_|AKIA|api_key|password|secret|BEGIN|eyJ|JWT
?e === imports
ii
?e === exports
iE
?e === symbols (top 50)
is~FUNC[:50]
?e === functions (head)
afl[:50]
?e === xrefs to system/execve
axt sym.imp.system
axt sym.imp.execve
axt sym.imp.popen
?e === hashed entry
pvj
"#;

/// Ghidra postScript that dumps the program's functions, imports and exports to
/// the file named by `DCP_GHIDRA_OUT`.
pub(super) const HEADLESS_ANALYSIS: &str = r#""""Ghidra postScript: dump analysis results as JSON to DCP_GHIDRA_OUT."""
import json
import os

OUT_PATH = os.environ.get("DCP_GHIDRA_OUT", "dcp_out.json")

program = currentProgram  # noqa: F821 - injected by Ghidra
fm = program.getFunctionManager()
st = program.getSymbolTable()

functions = []
for f in fm.getFunctions(True):
    functions.append({
        "name": f.getName(),
        "address": str(f.getEntryPoint()),
        "size": int(f.getBody().getNumAddresses()),
        "calling_convention": str(f.getCallingConventionName() or ""),
        "signature": str(f.getPrototypeString(False, False)),
    })

imports = [str(sym.getName()) for sym in st.getExternalSymbols()]

exports = []
for sym in st.getAllSymbols(True):
    if sym.isExternalEntryPoint():
        exports.append(str(sym.getName()))

result = {
    "program_name": str(program.getName()),
    "language": str(program.getLanguageID()),
    "image_base": "0x{:x}".format(program.getImageBase().getOffset()),
    "function_count": int(fm.getFunctionCount()),
    "functions": functions[:500],
    "imports": imports[:500],
    "exports": exports[:200],
}

with open(OUT_PATH, "w") as out:
    json.dump(result, out)
"#;

/// Ghidra postScript that decompiles the function named by its first argument.
pub(super) const HEADLESS_DECOMPILE: &str = r#""""Ghidra postScript: decompile a function (target passed as script arg)."""
import json
import os

OUT_PATH = os.environ.get("DCP_GHIDRA_OUT", "dcp_out.json")

# getScriptArgs() is the Ghidra-supported way to receive arguments — Ghidra
# splits the postScript line into [script_path, *argv] and exposes argv here.
# This is the surface that replaces the previous .format()-based injection.
args = getScriptArgs()  # noqa: F821 - injected by Ghidra
target = args[0] if args else ""

from ghidra.app.decompiler import DecompInterface  # noqa: F821

program = currentProgram  # noqa: F821
fm = program.getFunctionManager()

decomp = DecompInterface()
decomp.openProgram(program)

func = None
# Try by name first
for f in fm.getFunctions(True):
    if f.getName() == target:
        func = f
        break

# Try by address
if func is None:
    try:
        addr = program.getAddressFactory().getAddress(target)
        if addr is not None:
            func = fm.getFunctionContaining(addr)
    except Exception:
        pass

if func is None:
    payload = {"error": "function not found: " + target}
else:
    res = decomp.decompileFunction(func, 60, monitor)  # noqa: F821
    source = str(res.getDecompiledFunction().getC()) if res.decompileCompleted() else ""
    payload = {
        "function_name": func.getName(),
        "address": str(func.getEntryPoint()),
        "return_type": str(func.getReturnType()),
        "source": source,
    }

with open(OUT_PATH, "w") as out:
    json.dump(payload, out)
"#;

pub(super) fn ghidra_recon_script(binary: &str, script_name: &str) -> String {
    GHIDRA_RECON
        .replace("{binary}", binary)
        .replace("{script_name}", script_name)
}

pub(super) fn r2_recon_script(binary: &str) -> String {
    R2_RECON.replace("{binary}", binary)
}
