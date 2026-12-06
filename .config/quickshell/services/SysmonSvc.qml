pragma Singleton
import QtQuick
import Quickshell
import Quickshell.Io

// Client for ~/.config/hypr/sysmon's sysmond daemon (Unix socket at
// $XDG_RUNTIME_DIR/sysmond.sock) -- reuses its existing continuous
// background sampler/tiered-history buffer instead of re-implementing one
// here. Protocol: write "<metric>" or "<metric>:<tier>" once, then read one
// JSON snapshot line per second for as long as the socket stays open (see
// sysmon/src/lib.rs's Request/Tier). The five history metrics (net/cpu/
// mem/disk/temp) go through TieredSocket so callers can switch which of the
// 6 fixed granularities (10m/30m/6h/7d/7w/7mo) they're viewing; this is process-
// wide (one singleton, shared by every monitor's Bar.qml instance), so
// switching tier on one monitor's panel switches it everywhere -- a
// deliberate simplification rather than 5x-ing the live socket count.
QtObject {
    id: root

    readonly property var tierCodes: ["10m", "30m", "6h", "7d", "7w", "7mo"]
    readonly property var tierLabels: ({
        "10m": qsTr("last 10 minutes"),
        "30m": qsTr("last 30 minutes"),
        "6h": qsTr("last 6 hours"),
        "7d": qsTr("last 7 days"),
        "7w": qsTr("last 7 weeks"),
        "7mo": qsTr("last 7 months"),
    })

    readonly property TieredSocket netSock: TieredSocket { metricName: "net"; historyWanted: root.netHistRefs > 0 }
    readonly property TieredSocket cpuSock: TieredSocket { metricName: "cpu"; historyWanted: root.cpuHistRefs > 0 }
    readonly property TieredSocket memSock: TieredSocket { metricName: "mem"; historyWanted: root.memHistRefs > 0 }
    readonly property TieredSocket diskSock: TieredSocket { metricName: "disk"; historyWanted: root.diskHistRefs > 0 }
    readonly property TieredSocket tempSock: TieredSocket { metricName: "temp"; historyWanted: root.tempHistRefs > 0 }
    readonly property TieredSocket gpuSock: TieredSocket { metricName: "gpu"; includeProcs: root.gpuProcsRefs > 0; historyWanted: root.gpuHistRefs > 0 }

    // Graph-hover top-process history, one ProcHistSocket per attributable
    // "sub" -- see sysmon/src/lib.rs's Snapshot::ProcHist for the exact sub
    // string shapes. `tier` tracks the matching series socket's tier so a
    // hover tooltip lines its snapshots up with what the graph shows; each
    // `wanted` is a refcount (a panel refs on expand, unrefs on collapse via
    // refProcHist/unrefProcHist below) so a socket only streams while some
    // panel that could show it is open.
    //
    // net/gpu are dynamic -- an interface/GPU can be discovered after
    // startup -- so instead of one socket instantiated per name (a
    // Repeater's model would need to be the interface/GPU list itself,
    // which TieredSocket reshapes into a fresh array reference every tick
    // and would thrash the delegates constantly) this keeps a small fixed
    // pool of slots, index-matched to a STABLE name list that only changes
    // reference when the actual set of names changes.
    readonly property int _netSlots: 6 // headroom past the ~4 interfaces seen here
    readonly property int _gpuSlots: 3 // headroom past the 2 GPUs (iGPU+dGPU) seen here

    property var _netIfaceNames: []
    onNetInterfacesChanged: {
        const names = root.netInterfaces.map(i => i.name).slice().sort();
        if (JSON.stringify(names) !== JSON.stringify(root._netIfaceNames))
            root._netIfaceNames = names;
    }
    property var _gpuNames: []
    onGpuListChanged: {
        const names = root.gpuList.map(g => g.name);
        if (JSON.stringify(names) !== JSON.stringify(root._gpuNames))
            root._gpuNames = names;
    }
    function _netIfaceAt(i: int): string { return root._netIfaceNames[i] ?? ""; }
    function _gpuNameAt(i: int): string { return root._gpuNames[i] ?? ""; }

    property int procHistCpuRefs: 0
    property int procHistMemRefs: 0
    property int procHistNetRefs: 0
    property int procHistDiskRefs: 0
    property int procHistGpuRefs: 0

    readonly property ProcHistSocket procHistCpu: ProcHistSocket { sub: "cpu"; tier: root.cpuSock.tier; wanted: root.procHistCpuRefs > 0 }
    readonly property ProcHistSocket procHistMemRss: ProcHistSocket { sub: "mem:rss"; tier: root.memSock.tier; wanted: root.procHistMemRefs > 0 }
    readonly property ProcHistSocket procHistMemSwap: ProcHistSocket { sub: "mem:swap"; tier: root.memSock.tier; wanted: root.procHistMemRefs > 0 }
    readonly property ProcHistSocket procHistDiskRead: ProcHistSocket { sub: "disk:read"; tier: root.diskSock.tier; wanted: root.procHistDiskRefs > 0 }
    readonly property ProcHistSocket procHistDiskWrite: ProcHistSocket { sub: "disk:write"; tier: root.diskSock.tier; wanted: root.procHistDiskRefs > 0 }

    property list<ProcHistSocket> _netRxSlots: [
        ProcHistSocket { sub: root._netIfaceAt(0) ? "net:" + root._netIfaceAt(0) + ":rx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(1) ? "net:" + root._netIfaceAt(1) + ":rx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(2) ? "net:" + root._netIfaceAt(2) + ":rx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(3) ? "net:" + root._netIfaceAt(3) + ":rx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(4) ? "net:" + root._netIfaceAt(4) + ":rx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(5) ? "net:" + root._netIfaceAt(5) + ":rx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 }
    ]
    property list<ProcHistSocket> _netTxSlots: [
        ProcHistSocket { sub: root._netIfaceAt(0) ? "net:" + root._netIfaceAt(0) + ":tx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(1) ? "net:" + root._netIfaceAt(1) + ":tx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(2) ? "net:" + root._netIfaceAt(2) + ":tx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(3) ? "net:" + root._netIfaceAt(3) + ":tx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(4) ? "net:" + root._netIfaceAt(4) + ":tx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 },
        ProcHistSocket { sub: root._netIfaceAt(5) ? "net:" + root._netIfaceAt(5) + ":tx" : ""; tier: root.netSock.tier; wanted: root.procHistNetRefs > 0 }
    ]
    property list<ProcHistSocket> _gpuUtilSlots: [
        ProcHistSocket { sub: root._gpuNameAt(0) ? "gpu:" + root._gpuNameAt(0) + ":util" : ""; tier: root.gpuSock.tier; wanted: root.procHistGpuRefs > 0 },
        ProcHistSocket { sub: root._gpuNameAt(1) ? "gpu:" + root._gpuNameAt(1) + ":util" : ""; tier: root.gpuSock.tier; wanted: root.procHistGpuRefs > 0 },
        ProcHistSocket { sub: root._gpuNameAt(2) ? "gpu:" + root._gpuNameAt(2) + ":util" : ""; tier: root.gpuSock.tier; wanted: root.procHistGpuRefs > 0 }
    ]
    property list<ProcHistSocket> _gpuVramSlots: [
        ProcHistSocket { sub: root._gpuNameAt(0) ? "gpu:" + root._gpuNameAt(0) + ":vram" : ""; tier: root.gpuSock.tier; wanted: root.procHistGpuRefs > 0 },
        ProcHistSocket { sub: root._gpuNameAt(1) ? "gpu:" + root._gpuNameAt(1) + ":vram" : ""; tier: root.gpuSock.tier; wanted: root.procHistGpuRefs > 0 },
        ProcHistSocket { sub: root._gpuNameAt(2) ? "gpu:" + root._gpuNameAt(2) + ":vram" : ""; tier: root.gpuSock.tier; wanted: root.procHistGpuRefs > 0 }
    ]

    // Resolves an exact wire-protocol sub string (see sysmon's Snapshot::
    // ProcHist) to its socket's snapshot ring -- the one place that maps
    // "cpu" | "mem:rss" | "mem:swap" | "disk:read" | "disk:write" |
    // "net:<iface>:rx"/"tx" | "gpu:<name>:util"/"vram" to a live socket,
    // whether a fixed one or a pool slot. GraphPill calls this once per
    // seriesList entry's own `procSub` field (built in Bar.qml) and once
    // more for a pill's default/merged sub.
    function procHistSnaps(sub: string): var {
        switch (sub) {
        case "cpu": case "temp": return root.procHistCpu.snaps;
        case "mem:rss": return root.procHistMemRss.snaps;
        case "mem:swap": return root.procHistMemSwap.snaps;
        case "disk:read": return root.procHistDiskRead.snaps;
        case "disk:write": return root.procHistDiskWrite.snaps;
        }
        if (sub.startsWith("net:")) {
            const rest = sub.slice(4);
            const dir = rest.endsWith(":rx") ? "rx" : rest.endsWith(":tx") ? "tx" : "";
            if (!dir)
                return [];
            const iface = rest.slice(0, rest.length - 3);
            const idx = root._netIfaceNames.indexOf(iface);
            if (idx < 0)
                return [];
            const slot = (dir === "tx" ? root._netTxSlots : root._netRxSlots)[idx];
            return slot ? slot.snaps : [];
        }
        if (sub.startsWith("gpu:")) {
            const rest = sub.slice(4);
            const dim = rest.endsWith(":util") ? "util" : rest.endsWith(":vram") ? "vram" : "";
            if (!dim)
                return [];
            const name = rest.slice(0, rest.length - (dim.length + 1));
            const idx = root._gpuNames.indexOf(name);
            if (idx < 0)
                return [];
            const slot = (dim === "vram" ? root._gpuVramSlots : root._gpuUtilSlots)[idx];
            return slot ? slot.snaps : [];
        }
        return [];
    }
    // Coarse per-panel refcounts -- one panel wants ALL of its own
    // dimensions' sockets connected while it's open (hover just picks which
    // already-streaming ring to show), not one socket per hovered line.
    function refProcHist(metric: string): void {
        switch (metric) {
        case "cpu": case "temp": root.procHistCpuRefs++; break;
        case "mem": root.procHistMemRefs++; break;
        case "net": root.procHistNetRefs++; break;
        case "disk": root.procHistDiskRefs++; break;
        case "gpu": root.procHistGpuRefs++; break;
        }
    }
    function unrefProcHist(metric: string): void {
        switch (metric) {
        case "cpu": case "temp": root.procHistCpuRefs = Math.max(0, root.procHistCpuRefs - 1); break;
        case "mem": root.procHistMemRefs = Math.max(0, root.procHistMemRefs - 1); break;
        case "net": root.procHistNetRefs = Math.max(0, root.procHistNetRefs - 1); break;
        case "disk": root.procHistDiskRefs = Math.max(0, root.procHistDiskRefs - 1); break;
        case "gpu": root.procHistGpuRefs = Math.max(0, root.procHistGpuRefs - 1); break;
        }
    }

    function setNetTier(t: string): void { netSock.tier = t; }
    function setCpuTier(t: string): void { cpuSock.tier = t; }
    function setMemTier(t: string): void { memSock.tier = t; }
    function setDiskTier(t: string): void { diskSock.tier = t; }
    function setTempTier(t: string): void { tempSock.tier = t; }
    function setGpuTier(t: string): void { gpuSock.tier = t; }

    // Every non-loopback interface sysmond has seen, each with its own
    // rx_bps/tx_bps history -- e.g. [{name: "wlan0", rx_bps: [...], tx_bps:
    // [...]}, {name: "wg-wsl", ...}]. Bar.qml/GraphPill assign each a color.
    readonly property var netInterfaces: netSock.data.interfaces ?? []

    readonly property list<real> cpuTotal: cpuSock.data.total ?? []
    // One history array per logical CPU, index = core number.
    readonly property var cpuCores: cpuSock.data.cores ?? []
    // Samples-appended counter, for Graph.qml's data-anchored dash phase.
    readonly property real cpuSampleSeq: cpuSock.sampleSeq

    // Power lines (2026-09-19; battery-discharge line removed 2026-09-27 as
    // redundant with package+platform): each *Pct is percent of the HIGHER
    // of the two zones' all-time-highest watt readings -- a SHARED
    // ceiling, not each zone's own separate one (2026-09-27, fixing
    // "platform graph line is incorrect, its at 25W but reading is only
    // about 10W": two independent ceilings made line height mean a
    // different number of watts depending which line you looked at, so
    // Bar.qml's single right-hand watts axis could only ever be correct
    // for one of the two at a time). Already normalized server-side
    // (sysmond.rs) so it plots on the same 0-100 axis as cpuTotal/
    // cpuCores without clipping -- whichever zone's own peak is lower
    // just never visually reaches 100%, which is accurate. `*W` is the
    // current point-in-time watts (compact-pill/legend readout);
    // `*LimitW`, DESPITE THE NAME (kept for wire compatibility with the
    // old PL2 meaning) and despite being named per-zone, both carry that
    // SAME shared ceiling now -- what `*Pct` is actually measured against,
    // surfaced in Bar.qml's cpuLegend `desc` tooltip and rightAxisFormatter.
    // `cpuPsysW`/`cpuPsysPct` are NOT
    // the raw psys zone (2026-09-27, "make platform read not include cpu")
    // -- sysmond subtracts `power_w` out server-side first, so this is
    // "platform minus CPU package", additive with `cpuPowerW` rather than
    // inclusive of it. Sits at a flat 0 line wherever the underlying
    // source isn't available -- see rapl_cpu_power_monitoring memory /
    // lib.rs's Snapshot::Cpu comment.
    readonly property list<real> cpuPowerPct: cpuSock.data.power_pct ?? []
    readonly property real cpuPowerW: cpuSock.data.power_w ?? 0
    readonly property real cpuPowerLimitW: cpuSock.data.power_limit_w ?? 0
    readonly property list<real> cpuPsysPct: cpuSock.data.psys_pct ?? []
    readonly property real cpuPsysW: cpuSock.data.psys_w ?? 0
    readonly property real cpuPsysLimitW: cpuSock.data.psys_limit_w ?? 0

    readonly property list<real> tempC: tempSock.data.celsius ?? []

    readonly property list<real> memUsedPct: memSock.data.used_pct ?? []
    readonly property list<real> memCachedPct: memSock.data.cached_pct ?? []
    readonly property list<real> swapUsedPct: memSock.data.swap_used_pct ?? []
    // Swap activity (bytes/s of pages actually moving in/out right now),
    // distinct from swapUsedPct above (how full swap is) -- see sysmond's
    // Snapshot::Mem comment. From /proc/vmstat's pswpin/pswpout, diffed
    // tick-over-tick like any other byte-rate series.
    readonly property list<real> swapInBps: memSock.data.swap_in_bps ?? []
    readonly property list<real> swapOutBps: memSock.data.swap_out_bps ?? []

    // Every GPU on the machine, one object each (iGPU + dGPU on a hybrid
    // laptop). Per entry: name, vendor ("intel"|"nvidia"), the history
    // series util_pct / vram_pct / power_pct (vram & power are empty for the
    // iGPU -- no dedicated VRAM total, no board-power telemetry), the
    // point-in-time detail scalars (temp_c/power_w/power_limit_w/
    // vram_used_mb/vram_total_mb/sm_clock_mhz/mem_clock_mhz/enc_pct/dec_pct/
    // fan_pct), and `procs` (this GPU's top-10, value = memory MiB, util% in
    // `detail`). Fed by sysmond's `gpu_loop` (nvidia-smi) + `intel_gpu_loop`
    // (i915 fdinfo). `gpuPresent` gates the bar pill -- false on a machine
    // with no supported GPU, so the pill never appears.
    readonly property var gpuList: gpuSock.data.gpus ?? []
    readonly property bool gpuPresent: (gpuSock.data.gpus?.length ?? 0) > 0

    // [{pid, name, value}], value = %CPU of one core, or MB resident.
    property var topCpu: []
    property var topMem: []
    // value = combined sent+received KB over the last ~1s (nethogs trace
    // mode, sysmond's own subprocess -- see sysmond.rs's nethogs_loop).
    property var topNet: []
    // value = combined read+write KB/s over the last sample tick, from
    // /proc/[pid]/io -- excludes any process sysmond can't read (someone
    // else's, or one marked non-dumpable), see sysmond.rs's proc_io_bytes.
    property var topDisk: []

    // Whole-disk block devices, same shape as netInterfaces.
    readonly property var diskDevices: diskSock.data.devices ?? []

    // Filesystem *space* usage (percent full), separate from diskDevices'
    // I/O-rate history above -- that's per whole-disk block device, this is
    // per mounted filesystem, and changes slowly enough that polling `df`
    // every 60s (instead of sysmond's per-second sampler) is plenty.
    // [{name: "/", pcent: 46}, ...], restricted to the mounts listed in
    // ~/.config/quickshell/disk-usage-mounts.conf (user-editable, plain
    // text -- see that file's header) and ordered the same way, since a
    // btrfs root has one usage% per subvolume mount (/, /home, /var, ...
    // all read the same, would just be noise) and the FUSE remotes
    // (gdrive: etc.) are otherwise out of scope for local disk usage (see
    // memory) but the user does want specific ones surfaced here.
    property var _localUsage: []
    readonly property var diskUsage: _localUsage.concat(_rcloneUsage, _hostUsage)
    readonly property real rootUsagePct: {
        for (const d of root.diskUsage)
            if (d.name === "/")
                return d.pcent;
        return NaN;
    }

    // "82% 4.10/5.00T" -- percent, then used/total, always in TB so rows
    // line up in the panel.
    function _fmtUsage(pcent, used, total) {
        const tb = x => (x / 1099511627776).toFixed(2);
        return Math.round(pcent) + "% " + tb(used) + "/" + tb(total) + "T";
    }

    // Whole-disk device under a mount source (e.g. /dev/mapper/luks-x ->
    // nvme0n1), so a usage bar can take the same colour as that disk's
    // legend entry under the I/O graph. "" for non-block sources (rclone,
    // nfs). Parent map comes from `lsblk -rno NAME,PKNAME`, read once.
    property var _blkParent: ({})
    // Same tree keyed by kernel name (dm-0, nvme0n1p2, ...), for matching sysmond's device names.
    property var kernelParent: ({})
    property var _nameToKernel: ({})
    readonly property Process lsblkProc: Process {
        command: ["lsblk", "-rno", "NAME,KNAME,PKNAME"]
        running: true
        stdout: StdioCollector {
            onStreamFinished: {
                const m = {}, k = {}, nk = {};
                for (const l of text.trim().split("\n")) {
                    const [n, kn, pk] = l.split(" ");
                    if (n) m[n] = pk || "";
                    if (kn) k[kn] = pk || "";
                    if (n && kn) nk[n] = kn;
                }
                root._blkParent = m;
                root.kernelParent = k;
                root._nameToKernel = nk;
                if (root._lastDfText) root._parseDfOutput(root._lastDfText);
            }
        }
    }
    function _diskOf(source) {
        if (!source.startsWith("/dev/")) return "";
        let n = source.split("/").pop();
        // A device-mapper source is its own graph series (dm-0), not its disk.
        const kn = root._nameToKernel[n];
        if (kn && kn.startsWith("dm-")) return kn;
        for (let i = 0; i < 8 && root._blkParent[n]; i++)
            n = root._blkParent[n];
        return root._blkParent[n] === undefined ? "" : n;
    }

    property var _netSeen: ({})
    // nfs series names ("nfs:<dir>") present in the latest df run, unlike
    // _netSeen which is sticky; lets the graph show a mounted-but-idle share.
    property var netMounted: ({})
    property var _wantedMounts: []
    property string _lastDfText: ""

    // Re-applies the wanted-mounts filter to the last `df` run, without
    // waiting up to 60s for diskUsageTimer's next tick -- so editing the
    // config file takes effect close to immediately.
    readonly property FileView diskMountsConfig: FileView {
        path: `${Quickshell.env("HOME")}/.config/quickshell/disk-usage-mounts.conf`
        watchChanges: true
        onFileChanged: reload()
        onLoaded: {
            root._wantedMounts = text().split("\n")
                .map(l => l.trim())
                .filter(l => l.length > 0 && !l.startsWith("#"));
            if (root._lastDfText)
                root._parseDfOutput(root._lastDfText);
        }
        onLoadFailed: root._wantedMounts = ["/"];
    }

    function _parseDfOutput(text) {
        root._lastDfText = text;
        const lines = text.trim().split("\n");
        lines.shift(); // header: "Filesystem Type Use% Mounted on"
        const bySource = {};
        for (const line of lines) {
            const parts = line.trim().split(/\s+/);
            if (parts.length < 6)
                continue;
            const source = parts[0];
            const pcent = parseInt(parts[2]);
            const size = parseFloat(parts[3]);
            const used = parseFloat(parts[4]);
            const target = parts.slice(5).join(" ");
            if (isNaN(pcent))
                continue;
            // Dedupes multiple mounts of the same source (btrfs subvolumes
            // under one device) down to its shortest/topmost mount path,
            // before the wanted-list filter matches against it.
            const existing = bySource[source];
            if (!existing || target.length < existing.target.length)
                bySource[source] = { source, target, pcent, fstype: parts[1], label: root._fmtUsage(pcent, used, size), disk: /^(nfs|cifs|smb3)/.test(parts[1]) ? "nfs:" + target.split("/").pop() : root._diskOf(source) };
        }
        const bySourceOrTarget = {};
        for (const d of Object.values(bySource)) {
            bySourceOrTarget[d.source] = d;
            bySourceOrTarget[d.target] = d;
        }
        // Merge into the existing reading rather than replacing it outright:
        // a wanted mount missing from *this* run's output stays at its last
        // known value instead of dropping to "--%" (2026-09-06, root cause
        // of a briefly-blank disk-pill percentage report -- `timeout -k 2 8`
        // above only kills a wedged df call, it can't make it flush any of
        // its already-computed, still fully-buffered stdout first: a stale
        // FUSE remote further down df's mount list can SIGKILL the whole
        // run, discarding root's own reading too even though it was
        // computed and would've been printed first, well before df ever
        // got stuck. Confirmed real df output here lists local mounts,
        // including "/", ahead of every fuse.rclone/fuse.sshfs remote, so
        // this is exactly that ordering, not a rare edge case).
        // Positional, not name-keyed: `wanted` can be an rclone remote name
        // ("gdrive:") that doesn't match the resolved entry's own name
        // (its mount target, e.g. "/home/user1/gdrive-rclone"), so the only
        // reliable link back to a previous run's entry for the same wanted
        // mount is which _wantedMounts slot produced it -- true as long as
        // the config file didn't change in between, which is the only case
        // this can misalign, and only for one cycle.
        const prev = root._localUsage;
        const out = [];
        for (let i = 0; i < root._wantedMounts.length; i++) {
            const wanted = root._wantedMounts[i];
            const d = bySourceOrTarget[wanted];
            if (d)
                out.push({ name: d.target, pcent: d.pcent, label: d.label, disk: d.disk });
            else if (prev[i])
                out.push(prev[i]);
        }
        // Network filesystems (nfs/cifs) are included automatically rather
        // than via the conf: they're often autofs-mounted on demand (e.g.
        // /mnt/backups, idle-timeout 300) so a fixed entry would be
        // missing most of the time. Last reading is kept once seen.
        const nm = {};
        for (const d of Object.values(bySource))
            if (/^(nfs|cifs|smb3)/.test(d.fstype))
                nm["nfs:" + d.target.split("/").pop()] = true;
        root.netMounted = nm;
        for (const d of Object.values(bySource))
            if (/^(nfs|cifs|smb3)/.test(d.fstype))
                root._netSeen[d.target] = { name: d.target, pcent: d.pcent, label: d.label, disk: d.disk };
        for (const t of Object.keys(root._netSeen))
            if (!out.some(o => o.name === t))
                out.push(root._netSeen[t]);
        root._localUsage = out;
    }

    // FUSE mounts are excluded (2026-10-05): a stale rclone/sshfs remote
    // leaves `df` in uninterruptible (D state) I/O that even SIGKILL can't
    // end, and those stuck tasks refuse to freeze, so every suspend failed
    // ("Freezing user space processes failed", 600+ times overnight) and the
    // machine eventually hung. Local mounts only; remotes can't be listed in
    // disk-usage-mounts.conf any more.
    // Still wrapped in `timeout` in case a local mount wedges: a stale
    // remote wedges `df` in uninterruptible I/O indefinitely. Without the timeout a wedged run
    // sits at `running: true` forever: disk usage stops updating, and the
    // 60s timer firing again on top of the stuck child was orphaning
    // processes under quickshell's spawn path (observed as accumulating
    // <defunct> children). `-k 2 8`: SIGTERM at 8s, SIGKILL 2s later.
    readonly property Process dfProc: Process {
        command: ["timeout", "-k", "2", "8",
                  "df", "-B1", "--output=source,fstype,pcent,size,used,target",
                  "-x", "tmpfs", "-x", "devtmpfs", "-x", "overlay", "-x", "squashfs", "-x", "efivarfs", "-x", "autofs",
                  "-x", "fuse", "-x", "fuse.rclone", "-x", "fuse.sshfs", "-x", "fuse.gvfsd-fuse", "-x", "fuse.portal", "-x", "fuse.mergerfs"]
        stdout: StdioCollector {
            onStreamFinished: root._parseDfOutput(text)
        }
    }

    // rclone remotes' own quota/usage (2026-10-07), independent of what is
    // mounted: `rclone config dump` names the remotes, those with a `remote =`
    // are overlays (crypt/alias/...) of another remote and skipped, and
    // `rclone about` asks each real backend directly (backends without
    // About(), e.g. S3, are omitted). Network calls, but a plain killable
    // child process -- no FUSE statfs, so nothing here can block suspend.
    property var _rcloneUsage: []
    readonly property Process rcloneProc: Process {
        command: ["timeout", "-k", "2", "25", "sh", `${Quickshell.env("HOME")}/.config/quickshell/services/rclone-usage.sh`]
        stdout: StdioCollector {
            onStreamFinished: {
                const out = [];
                for (const line of text.split("\n").sort()) {
                    const i = line.indexOf(" ");
                    if (i < 0) continue;
                    let j;
                    try { j = JSON.parse(line.slice(i + 1)); } catch (e) { continue; }
                    if (!j.total || j.used === undefined) continue;
                    out.push({ name: "rclone:" + line.slice(0, i), disk: "rclone:" + line.slice(0, i), pcent: 100 * j.used / j.total,
                               label: root._fmtUsage(100 * j.used / j.total, j.used, j.total) });
                }
                root._rcloneUsage = out;
            }
        }
    }
    readonly property Timer rcloneTimer: Timer {
        interval: 600000
        running: true
        repeat: true
        triggeredOnStart: true
        onTriggered: if (!root.rcloneProc.running) root.rcloneProc.running = true;
    }

    // host2's root filesystem over ssh (2026-12-06), polled every 30 min --
    // slower than the other rows. Plain killable ssh child, no FUSE.
    property var _hostUsage: []
    readonly property Process hostUsageProc: Process {
        command: ["timeout", "-k", "2", "30", "ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "host2", "df -B1 --output=size,used /"]
        stdout: StdioCollector {
            onStreamFinished: {
                const f = text.trim().split("\n").pop().trim().split(/\s+/);
                const total = Number(f[0]), used = Number(f[1]);
                if (!(total > 0) || isNaN(used)) return;   // keep last reading
                const pc = 100 * used / total;
                root._hostUsage = [{ name: "ssh:host2", pcent: pc, label: root._fmtUsage(pc, used, total) }];
            }
        }
    }
    readonly property Timer hostUsageTimer: Timer {
        interval: 1800000
        running: true
        repeat: true
        triggeredOnStart: true
        onTriggered: if (!root.hostUsageProc.running) root.hostUsageProc.running = true;
    }

    readonly property Timer diskUsageTimer: Timer {
        interval: 60000
        running: true
        repeat: true
        triggeredOnStart: true
        // Single-flight: never start a second `df` while the previous one
        // is still going (a slow remote can take longer than the interval).
        onTriggered: if (!root.dfProc.running) root.dfProc.running = true;
    }

    function socketPath(): string {
        return `${Quickshell.env("XDG_RUNTIME_DIR")}/sysmond.sock`;
    }

    // On-demand panel data (2026-09-05: "data that shows up in panels ...
    // isn't needed until that panel gets opened"). Each of these counts how
    // many currently-expanded panels want that metric's per-process data --
    // could be more than one pill across monitors (cpu's list is also
    // shown by the temp panel as a heat proxy, and either panel on either
    // monitor's Bar.qml instance can be open at once), so it's a refcount,
    // not a bool, incremented/decremented by GraphPill's onExpandedChanged
    // via ref*()/unref*() below. The matching sockets only connect (and
    // sysmond only does the expensive work behind them -- a full-process
    // scan for cpu/mem/disk, the nethogs subprocess for net, nvidia-smi
    // pmon + the intel per-process ranking for gpu) while their count is
    // above zero; see sysmond.rs's Demand.
    property int topCpuRefs: 0
    property int topMemRefs: 0
    property int topNetRefs: 0
    property int topDiskRefs: 0
    property int gpuProcsRefs: 0

    // Per-metric history demand -- same refcount idea as the top-procs
    // demand above, incremented/decremented by each GraphPill's
    // onExpandedChanged (Bar.qml) via refHistory()/unrefHistory(). While a
    // metric's count is 0 its TieredSocket keeps only the latest sample
    // instead of the full 600-point rolling buffer (see TieredSocket.qml's
    // `historyWanted`); the always-visible compact pills only ever need
    // that latest value, and re-deriving three monitors' worth of bindings
    // off a fresh 600-point merge every second when nothing is even
    // graphing it was the bulk of qs's steady-state CPU.
    property int netHistRefs: 0
    property int cpuHistRefs: 0
    property int memHistRefs: 0
    property int diskHistRefs: 0
    property int tempHistRefs: 0
    property int gpuHistRefs: 0

    // unref*() clears the corresponding array back to [] once its refcount
    // hits zero -- topCpu/topMem/topNet/topDisk only ever get *reassigned*
    // on an incoming socket message (see each socket's onRead below), never
    // on disconnect, so without this a reopened panel would briefly flash
    // whatever was last shown before this session's real (or the
    // placeholder-then-real) data arrives -- reported 2026-09-06: "flash
    // for a split second, then disappear, then reappear 1-2s later".
    function refTopCpu(): void { root.topCpuRefs++; }
    function unrefTopCpu(): void {
        root.topCpuRefs = Math.max(0, root.topCpuRefs - 1);
        if (root.topCpuRefs === 0)
            root.topCpu = [];
    }
    function refTopMem(): void { root.topMemRefs++; }
    function unrefTopMem(): void {
        root.topMemRefs = Math.max(0, root.topMemRefs - 1);
        if (root.topMemRefs === 0)
            root.topMem = [];
    }
    function refTopNet(): void { root.topNetRefs++; }
    function unrefTopNet(): void {
        root.topNetRefs = Math.max(0, root.topNetRefs - 1);
        if (root.topNetRefs === 0)
            root.topNet = [];
    }
    function refTopDisk(): void { root.topDiskRefs++; }
    function unrefTopDisk(): void {
        root.topDiskRefs = Math.max(0, root.topDiskRefs - 1);
        if (root.topDiskRefs === 0)
            root.topDisk = [];
    }
    function refGpuProcs(): void { root.gpuProcsRefs++; }
    function unrefGpuProcs(): void { root.gpuProcsRefs = Math.max(0, root.gpuProcsRefs - 1); }

    function refHistory(metric: string): void {
        switch (metric) {
        case "net": root.netHistRefs++; break;
        case "cpu": root.cpuHistRefs++; break;
        case "mem": root.memHistRefs++; break;
        case "disk": root.diskHistRefs++; break;
        case "temp": root.tempHistRefs++; break;
        case "gpu": root.gpuHistRefs++; break;
        }
    }
    function unrefHistory(metric: string): void {
        switch (metric) {
        case "net": root.netHistRefs = Math.max(0, root.netHistRefs - 1); break;
        case "cpu": root.cpuHistRefs = Math.max(0, root.cpuHistRefs - 1); break;
        case "mem": root.memHistRefs = Math.max(0, root.memHistRefs - 1); break;
        case "disk": root.diskHistRefs = Math.max(0, root.diskHistRefs - 1); break;
        case "temp": root.tempHistRefs = Math.max(0, root.tempHistRefs - 1); break;
        case "gpu": root.gpuHistRefs = Math.max(0, root.gpuHistRefs - 1); break;
        }
    }

    readonly property Socket topCpuSocket: Socket {
        path: root.socketPath()
        connected: root.topCpuRefs > 0
        onConnectedChanged: if (connected) write("topcpu\n")
        parser: SplitParser {
            splitMarker: "\n"
            onRead: data => { root.topCpu = JSON.parse(data).procs; }
        }
    }

    readonly property Socket topMemSocket: Socket {
        path: root.socketPath()
        connected: root.topMemRefs > 0
        onConnectedChanged: if (connected) write("topmem\n")
        parser: SplitParser {
            splitMarker: "\n"
            onRead: data => { root.topMem = JSON.parse(data).procs; }
        }
    }

    readonly property Socket topNetSocket: Socket {
        path: root.socketPath()
        connected: root.topNetRefs > 0
        onConnectedChanged: if (connected) write("topnet\n")
        parser: SplitParser {
            splitMarker: "\n"
            onRead: data => { root.topNet = JSON.parse(data).procs; }
        }
    }

    readonly property Socket topDiskSocket: Socket {
        path: root.socketPath()
        connected: root.topDiskRefs > 0
        onConnectedChanged: if (connected) write("topdisk\n")
        parser: SplitParser {
            splitMarker: "\n"
            onRead: data => { root.topDisk = JSON.parse(data).procs; }
        }
    }

    // Re-assert a socket if sysmond drops it while still wanted (dev
    // restarts, package upgrades) -- `connected: root.topXxxRefs > 0` only
    // re-fires when the ref *count* changes, not when the daemon-side
    // connection silently dies out from under an unchanged true value, so
    // this timer is still needed as the same fix TieredSocket.qml's own
    // timer applies. Only touches sockets that are actually wanted right
    // now -- never force-reconnects one nobody's asked for.
    readonly property Timer reconnectTimer: Timer {
        interval: 2000
        repeat: true
        running: (root.topCpuRefs > 0 && !root.topCpuSocket.connected)
            || (root.topMemRefs > 0 && !root.topMemSocket.connected)
            || (root.topNetRefs > 0 && !root.topNetSocket.connected)
            || (root.topDiskRefs > 0 && !root.topDiskSocket.connected)
        onTriggered: {
            if (root.topCpuRefs > 0)
                root.topCpuSocket.connected = true;
            if (root.topMemRefs > 0)
                root.topMemSocket.connected = true;
            if (root.topNetRefs > 0)
                root.topNetSocket.connected = true;
            if (root.topDiskRefs > 0)
                root.topDiskSocket.connected = true;
        }
    }
}
