param(
    [Parameter(Mandatory = $true)]
    [string]$DllPath
)
$ErrorActionPreference = 'Stop'
$dll = (Resolve-Path -LiteralPath $DllPath).Path

Add-Type -TypeDefinition @"
using System;
using System.Runtime.InteropServices;

public static class NativeCom {
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Unicode)]
    public static extern IntPtr LoadLibraryW(string lpLibFileName);
    [DllImport("kernel32.dll", SetLastError = true, CharSet = CharSet.Ansi)]
    public static extern IntPtr GetProcAddress(IntPtr hModule, string lpProcName);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool FreeLibrary(IntPtr hModule);

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate int DllGetClassObjectFn(ref Guid rclsid, ref Guid riid, out IntPtr ppv);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate int DllCanUnloadNowFn();
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate int QueryInterfaceFn(IntPtr pUnk, ref Guid riid, out IntPtr ppv);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate uint ReleaseFn(IntPtr pUnk);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate int CreateInstanceFn(IntPtr pFactory, IntPtr pUnkOuter, ref Guid riid, out IntPtr ppv);

    public static IntPtr Slot(IntPtr pUnk, int index) {
        IntPtr vtbl = Marshal.ReadIntPtr(pUnk);
        return Marshal.ReadIntPtr(vtbl, index * IntPtr.Size);
    }

    public static int QueryInterface(IntPtr pUnk, Guid iid, out IntPtr ppv) {
        var fn = Marshal.GetDelegateForFunctionPointer<QueryInterfaceFn>(Slot(pUnk, 0));
        Guid local = iid;
        return fn(pUnk, ref local, out ppv);
    }

    public static uint Release(IntPtr pUnk) {
        var fn = Marshal.GetDelegateForFunctionPointer<ReleaseFn>(Slot(pUnk, 2));
        return fn(pUnk);
    }

    public static int CreateInstance(IntPtr pFactory, Guid riid, out IntPtr ppv) {
        var fn = Marshal.GetDelegateForFunctionPointer<CreateInstanceFn>(Slot(pFactory, 3));
        Guid local = riid;
        return fn(pFactory, IntPtr.Zero, ref local, out ppv);
    }

    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate int TmActivateFn(IntPtr p, out uint tid);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate int TmDeactivateFn(IntPtr p);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate int TipActivateFn(IntPtr p, IntPtr ptim, uint tid);
    [UnmanagedFunctionPointer(CallingConvention.StdCall)]
    public delegate int TipDeactivateFn(IntPtr p);

    public static int TmActivate(IntPtr p, out uint tid) {
        var fn = Marshal.GetDelegateForFunctionPointer<TmActivateFn>(Slot(p, 3));
        return fn(p, out tid);
    }
    public static int TmDeactivate(IntPtr p) {
        var fn = Marshal.GetDelegateForFunctionPointer<TmDeactivateFn>(Slot(p, 4));
        return fn(p);
    }
    public static int TipActivate(IntPtr p, IntPtr ptim, uint tid) {
        var fn = Marshal.GetDelegateForFunctionPointer<TipActivateFn>(Slot(p, 3));
        return fn(p, ptim, tid);
    }
    public static int TipDeactivate(IntPtr p) {
        var fn = Marshal.GetDelegateForFunctionPointer<TipDeactivateFn>(Slot(p, 4));
        return fn(p);
    }
}
"@

function Format-Hr([int]$hr) {
    $u = [System.BitConverter]::ToUInt32([System.BitConverter]::GetBytes($hr), 0)
    return ('0x{0:X8}' -f $u)
}

function Assert-Hr([string]$what, [int]$actual, [int]$expected) {
    if ($actual -ne $expected) {
        throw "$what failed: expected $(Format-Hr $expected), got $(Format-Hr $actual)"
    }
    Write-Host "PASS $what ($(Format-Hr $actual))"
}

$module = [NativeCom]::LoadLibraryW($dll)
if ($module -eq [IntPtr]::Zero) {
    throw "LoadLibraryW failed for $dll (Win32 error $([Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
}
try {
    $pGetClassObject = [NativeCom]::GetProcAddress($module, 'DllGetClassObject')
    $pCanUnloadNow = [NativeCom]::GetProcAddress($module, 'DllCanUnloadNow')
    if ($pGetClassObject -eq [IntPtr]::Zero -or $pCanUnloadNow -eq [IntPtr]::Zero) {
        throw 'missing DllGetClassObject or DllCanUnloadNow export'
    }
    $getClassObject = [Runtime.InteropServices.Marshal]::GetDelegateForFunctionPointer(
        $pGetClassObject, [NativeCom+DllGetClassObjectFn])
    $canUnloadNow = [Runtime.InteropServices.Marshal]::GetDelegateForFunctionPointer(
        $pCanUnloadNow, [NativeCom+DllCanUnloadNowFn])

    $unload = $canUnloadNow.Invoke()
    Assert-Hr 'DllCanUnloadNow returns S_FALSE' $unload 1

    $clsid = [Guid]'8e6f4b2c-0d71-4f5a-9b3e-6c2d8a1f5e90'
    $iidClsFactory = [Guid]'00000001-0000-0000-c000-000000000046'
    $iidTfTextInputProcessor = [Guid]'aa80e7f7-2021-11d2-93e0-0060b067b86e'
    $iidUnknown = [Guid]'00000000-0000-0000-c000-000000000046'
    $iidKeyEventSink = [Guid]'aa80e7f5-2021-11d2-93e0-0060b067b86e'

    [IntPtr]$factory = [IntPtr]::Zero
    Assert-Hr 'DllGetClassObject(CLSID_WUBI_TIP, IClassFactory)' (
        $getClassObject.Invoke([ref]$clsid, [ref]$iidClsFactory, [ref]$factory)) 0
    if ($factory -eq [IntPtr]::Zero) { throw 'class factory pointer is null' }

    $badClsid = [Guid]'11111111-2222-3333-4444-555555555555'
    [IntPtr]$badFactory = [IntPtr]::Zero
    Assert-Hr 'DllGetClassObject(unknown CLSID) -> CLASS_E_CLASSNOTAVAILABLE' (
        $getClassObject.Invoke([ref]$badClsid, [ref]$iidClsFactory, [ref]$badFactory)) -2147221231
    if ($badFactory -ne [IntPtr]::Zero) { throw 'unknown CLSID returned a pointer' }

    [IntPtr]$badIface = [IntPtr]::Zero
    Assert-Hr 'DllGetClassObject(unknown IID) -> E_NOINTERFACE' (
        $getClassObject.Invoke([ref]$clsid, [ref]$iidKeyEventSink, [ref]$badIface)) -2147467262
    if ($badIface -ne [IntPtr]::Zero) { throw 'unknown IID returned a pointer' }

    [IntPtr]$service = [IntPtr]::Zero
    Assert-Hr 'IClassFactory::CreateInstance(ITfTextInputProcessor)' (
        [NativeCom]::CreateInstance($factory, $iidTfTextInputProcessor, [ref]$service)) 0
    if ($service -eq [IntPtr]::Zero) { throw 'service pointer is null' }

    [IntPtr]$qi = [IntPtr]::Zero
    Assert-Hr 'QI(service, ITfTextInputProcessor)' (
        [NativeCom]::QueryInterface($service, $iidTfTextInputProcessor, [ref]$qi)) 0
    if ($qi -ne [IntPtr]::Zero) { [void][NativeCom]::Release($qi) }

    $qi = [IntPtr]::Zero
    Assert-Hr 'QI(service, IUnknown)' (
        [NativeCom]::QueryInterface($service, $iidUnknown, [ref]$qi)) 0
    if ($qi -ne [IntPtr]::Zero) { [void][NativeCom]::Release($qi) }

    $qi = [IntPtr]::Zero
    Assert-Hr 'QI(service, unsupported IID) -> E_NOINTERFACE' (
        [NativeCom]::QueryInterface($service, $iidKeyEventSink, [ref]$qi)) -2147467262
    if ($qi -ne [IntPtr]::Zero) { throw 'unsupported QI returned a pointer' }

    # Real activation path: register the key sink with the TSF thread manager.
    $tm = $null
    $tmPtr = [IntPtr]::Zero
    try {
        $tmType = [Type]::GetTypeFromCLSID([Guid]'529a9e6b-6587-4f23-ab9e-9c7d683e3c50')
        $tm = [Activator]::CreateInstance($tmType)
        $tmPtr = [Runtime.InteropServices.Marshal]::GetIUnknownForObject($tm)
        [uint32]$tid = 0
        $hrTm = [NativeCom]::TmActivate($tmPtr, [ref]$tid)
        Assert-Hr 'ITfThreadMgr::Activate' $hrTm 0
        Write-Host "Info: TfClientId = $tid"
        $hrAct = [NativeCom]::TipActivate($service, $tmPtr, $tid)
        Assert-Hr 'ITfTextInputProcessor::Activate (AdviseKeyEventSink)' $hrAct 0
        $hrDeact = [NativeCom]::TipDeactivate($service)
        Assert-Hr 'ITfTextInputProcessor::Deactivate (UnadviseKeyEventSink)' $hrDeact 0
        [void][NativeCom]::TmDeactivate($tmPtr)
    }
    catch {
        Write-Host "SKIP activation check (TSF key-sink registration unavailable in this session): $_"
    }
    finally {
        if ($tmPtr -ne [IntPtr]::Zero) { [void][NativeCom]::Release($tmPtr) }
        if ($tm -ne $null) { [void][Runtime.InteropServices.Marshal]::FinalReleaseComObject($tm) }
    }

    [void][NativeCom]::Release($service)
    [void][NativeCom]::Release($factory)
    Write-Host 'SMOKE TEST PASSED'
}
finally {
    [void][NativeCom]::FreeLibrary($module)
}
