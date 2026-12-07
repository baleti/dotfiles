import QtQuick
import QtQuick.Layouts
import "../theme"
import "../components"

// Compact "value + icon" pill that expands down into a Graph on hover,
// backed by sysmond's rolling history (see services/SysmonSvc.qml) --
// same idea as the KDE Plasma network/cpu graph widgets this replaces,
// and visually matching the existing alt+mod+n/p/t/m sysmon-graph popups.
Rectangle {
    id: root

    // Per-bar override (Bar.qml shrinks it when the bar runs out of room).
    property int fontSize: Theme.fontSize

    property string icon: ""
    // Per-pill override for the compact icon's pixel size -- some glyph sets
    // (Material Design's expansion-card, say) draw much smaller than Font
    // Awesome's inside the same em box, so a pill can bump this to match the
    // others visually. Only the primary icon; the secondary stays at
    // Theme.fontSize.
    property real iconPixelSize: fontSize
    property string compactText: ""
    // > 0 fixes the compact value's width (right-aligned) so widgets whose
    // text length varies with magnitude (byte rates: "8 KB/s" vs "1.2
    // MB/s") don't constantly resize the whole pill as the value changes.
    property real compactTextWidth: -1
    property string title: ""
    property string valueLabel: ""

    // "single" (series/color1) or "overlay" (seriesList)
    property string mode: "single"
    property list<real> series: []
    property var seriesList: []
    // Forwarded to Graph.qml -- see its `sampleSeq` comment (dash phase).
    property real sampleSeq: 0
    property real maxValue: 100
    // Overlay mode only -- passthrough to Graph.fillOverlay. Off for the
    // GPU pill (request 2026-09-06), on (default) everywhere else.
    property bool fillOverlay: true
    // Overlay mode only -- passthrough to Graph.secondaryOnTop. On for the
    // GPU pill only (request 2026-09-06), off (default) everywhere else.
    property bool secondaryOnTop: false
    // Overlay mode only -- passthrough to Graph.lineWidth. Thicker for
    // GPU, thinner for CPU, default (1.0) everywhere else (request
    // 2026-09-06).
    property real lineWidth: 1.0

    // 0..1 (or NaN to opt out): how "high" this metric currently is. Drives
    // the compact value/icon colour along Theme's calm->hot intensity ramp,
    // and -- in single mode -- the graph line/fill colour too.
    property real valueFraction: NaN
    readonly property bool graded: !isNaN(valueFraction)
    readonly property color gradedColor: graded ? Theme.rampColor(valueFraction) : Theme.text

    property color color1: graded ? gradedColor : Theme.cyan

    // Optional second always-visible icon+value in the SAME box, e.g. the
    // memory pill's swap readout -- a separate ramped color from the
    // primary metric since e.g. memory can be comfortable while swap is
    // under pressure (or vice versa). Empty icon (the default) omits this
    // whole group, so every other GraphPill is unaffected.
    property string secondaryIcon: ""
    property string secondaryText: ""
    // When true (default) the secondary group is set off from the primary
    // value by a thin vertical divider; when false they're just separated
    // by blank space (disk pill -- the I/O rate and "/ NN%" read fine
    // without a rule between them).
    property bool secondaryDivider: true
    property real secondaryValueFraction: NaN
    readonly property color secondaryColor: !isNaN(secondaryValueFraction) ? Theme.rampColor(secondaryValueFraction) : Theme.text

    // Formats a raw value (0..maxValue) for the y-axis label column --
    // Bar.qml overrides per-widget (percent for cpu/mem, a byte-rate
    // string for net/disk, "N°C" for temperature).
    property var yAxisFormatter: v => Math.round(v)
    readonly property var gridFractions: [0, 0.25, 0.5, 0.75, 1.0]
    // Optional second axis column, opposite the percent one (request
    // 2026-09-27, CPU pill: "second column ... showing actual wattage
    // figures scaled to maximum readings ever"). null (default, every
    // other pill) means no column at all -- takes the SAME 0..1 fraction
    // the left axis's `gridFractions` already uses, not a raw value, since
    // the CPU pill's two power lines each auto-scale against their OWN
    // independently-tracked all-time-max (see cpuPowerLines' comment) --
    // there's no single shared "maxValue" a formatter here could multiply
    // by the way `yAxisFormatter` does; the fraction lets Bar.qml apply
    // each line's own max itself.
    property var rightAxisFormatter: null

    // [{name, color}] -- shown under the graph when non-empty. An entry may
    // also set `desc` (2026-09-27, CPU pill's Power/Platform rows) -- plain
    // explanatory text shown in a hover tooltip over that legend row, for a
    // metric whose name alone doesn't say what it actually measures.
    property var legendItems: []
    // Shared by both legend Flow blocks below -- which row's tooltip (if
    // any) is showing, and where to anchor it. Set by each row's own
    // HoverHandler, read by the one tooltip Rectangle near the bottom of
    // this file.
    property string _legendHoverDesc: ""
    property point _legendHoverPos: Qt.point(0, 0)
    // [{name, pcent}] -- shown as a labelled bar per entry, under the graph
    // (above legendItems/topProcs) when non-empty. Percent-of-capacity
    // readings (e.g. disk space used) rather than the graph's own
    // time-series metric, so they get their own subsection instead of
    // being folded into legendItems (which is just a color key).
    property var usageItems: []
    // [{ label, rows: [{name, value}], procs: [{name, detail, value}],
    //    procUnit }] -- one titled block per subject (the GPU pill: one per
    // GPU) that carries BOTH its detail rows and its own process table, so
    // the subject's name isn't repeated. Used instead of topProcs when set.
    property var sections: []
    // [{name, value}] -- plain name/value rows (memory pill's swap in/out
    // readout), styled like one `sections` entry's own detail rows but
    // without a title or a process sub-table, and shown alongside a normal
    // topProcs table rather than replacing it the way `sections` does.
    property var detailRows: []
    // [{name, value}] -- top-10 list shown when non-empty.
    property var topProcs: []
    property string topUnit: ""
    // Overrides the "Top processes" heading -- used by temperature, where
    // this is really "top CPU users" as a heat proxy, not a real per-
    // process temperature attribution (the kernel has no such thing).
    property string topLabel: qsTr("Top processes")

    // Graph-hover top-process tooltip. Two sources, depending on what's
    // hovered:
    //  - a specific LINE, when `seriesList`'s matching entry (by name, the
    //    same one Graph.qml's hover-bolding already matches) carries its
    //    own `procSnaps` ring (set in Bar.qml -- e.g. the GPU panel's VRAM
    //    line carries that GPU's VRAM ring, not its utilisation one) --
    //    "for those that you can meaningfully attribute their contribution"
    //    (2026-09-11).
    //  - otherwise (empty space, or a pill with no per-line attribution at
    //    all, e.g. CPU's per-core lines) `_mergedSnaps`: every DISTINCT
    //    attributable ring among `seriesList`'s entries (deduped by ring
    //    identity, so e.g. mem's Cached line reusing Used's RSS ring isn't
    //    double-counted; `procMerge: false` opts a line out entirely, e.g.
    //    GPU's VRAM line -- summing MB into a %-utilisation total makes no
    //    sense), summed per process -- if that comes up empty (no
    //    attributable lines at all), `procHistSnaps` is the pill's own
    //    plain default ring (cpu/temp -- set directly in Bar.qml, no
    //    seriesList entries carry per-line rings for those).
    property var procHistSnaps: []
    property var procHistValueFmt: v => v.toFixed(1)
    // Header-line ("N ago * peak ...") formatter override for when the
    // pill's own default ring's peak-selection value isn't in the graph's
    // own y-axis unit -- just temp, whose ring is cpu's (no per-process
    // temperature exists) so its value is a CPU %, not °C.
    property var procHistHeaderFmt: null
    // Passthrough to Graph.lineHoverHighlight.
    property bool lineHoverHighlight: true
    // Puts the legend on the same line as the tier (10m..7mo) buttons
    // instead of its own line above them (request 2026-09-19, CPU pill) --
    // opt-in, not the default, since a long legend (net's interface list,
    // GPU's per-GPU names) would get squeezed by the tier buttons sharing
    // its line; only worth it for a short, fixed-length legend like CPU's
    // three power lines.
    property bool legendSharesTierLine: false

    readonly property bool hoverTipActive: root.expanded && graph.hoveredIndex >= 0

    // Cursor position in this pill's coordinates -- both hover popups anchor
    // off it. Recomputed whenever the Graph's tracked cursor moves.
    readonly property point _hoverCursorInPill: graph.mapToItem(root, graph.hoveredPixelX, graph.hoveredPixelY)

    // The legend colour of the line currently under the cursor (Graph only
    // tracks its name), for the little name chip. Empty string when no line
    // is hovered or the pill has no legend (e.g. CPU).
    readonly property color _hoveredLineColor: {
        for (const l of root.legendItems)
            if (l.name === graph.hoveredLegendName)
                return l.color;
        return Theme.text;
    }

    // The seriesList entry matching the currently-hovered line, if any --
    // "" (nothing hovered, or single-mode's sentinel) naturally finds
    // nothing since seriesList is only populated in overlay mode.
    // By index, not by matching `graph.hoveredLegendName` -- two lines can
    // deliberately share one `name` (net/disk's rx+tx under one legend row,
    // so they bold together), and attribution needs to know exactly WHICH
    // one the cursor is nearest, not just the shared name.
    readonly property var _hoveredSeriesEntry: root.seriesList[graph.hoveredSeriesIndex] ?? null

    // Which rings feed the empty-space merge (dedup by identity, skip
    // procMerge:false) -- cheap, touches only ring *references*, never
    // ring *contents*, so this stays fast regardless of how much history
    // each ring holds or how many GPUs/interfaces/devices are in play.
    readonly property var _mergeRings: {
        const rings = [];
        for (const s of root.seriesList) {
            if (!s.procSnaps || s.procMerge === false)
                continue;
            if (!rings.includes(s.procSnaps))
                rings.push(s.procSnaps);
        }
        return rings;
    }
    readonly property int _mergedLen: {
        const rings = root._mergeRings;
        return rings.length > 0 ? Math.min(...rings.map(r => r.length)) : 0;
    }
    // Merges just the ONE point at merged-index `i` (0 = oldest), on
    // demand -- see hoverSnap below, the only caller. Reworked 2026-09-11
    // (reported same-day: hovering a multi-ring pill's graph froze
    // quickshell solid, ~100% CPU, not tied to how fast the mouse kept
    // moving) from eagerly rebuilding the FULL merged history -- up to
    // TIER_CAPACITY (600) points, each summing every ring's per-process
    // totals and sorting them -- every time this recomputed, even though
    // hoverSnap only ever reads ONE index of the result. Root cause of the
    // freeze itself was never pinned down for certain (gdb/strace were
    // both unavailable in the environment this was diagnosed from, so no
    // live stack trace of the hung process was possible) -- this is a
    // structural fix on general efficiency grounds (O(rings * procs) per
    // actual hover query instead of O(minLen * rings * procs) on every
    // recompute, a ~600x reduction at full ring capacity) rather than a
    // fix for a specifically identified line, but it removes the one
    // genuinely unbounded cost in this path regardless of what exactly
    // was triggering it.
    function _mergedSnapAt(i) {
        const rings = root._mergeRings;
        const minLen = root._mergedLen;
        if (rings.length === 0 || i < 0 || i >= minLen)
            return null;
        const totals = {};
        let value = 0;
        let secsAgo = 0;
        for (const ring of rings) {
            const snap = ring[ring.length - minLen + i];
            value += snap.value;
            secsAgo = Math.max(secsAgo, snap.secs_ago);
            for (const p of snap.procs) {
                const e = totals[p.pid] ?? { pid: p.pid, name: p.name, detail: p.detail, value: 0, util_pct: p.util_pct };
                e.value += p.value;
                totals[p.pid] = e;
            }
        }
        const procs = Object.values(totals).sort((a, b) => b.value - a.value).slice(0, 6);
        return { secs_ago: secsAgo, value, procs };
    }

    // The snapshot lined up with the graph point under the cursor -- every
    // ring here is tail-aligned with the graph's own series for the same
    // tier (both finalize a bucket together server-side), so index by
    // distance from the end. Tolerates a small length mismatch at the
    // moving edge.
    readonly property var hoverSnap: {
        if (!root.hoverTipActive)
            return null;
        const entry = root._hoveredSeriesEntry;
        if (entry && entry.procSnaps) {
            const s = entry.procSnaps;
            const idx = s.length - graph._pointCount() + graph.hoveredIndex;
            return (idx >= 0 && idx < s.length) ? s[idx] : null;
        }
        const mergedLen = root._mergedLen;
        if (mergedLen > 0) {
            const idx = mergedLen - graph._pointCount() + graph.hoveredIndex;
            return root._mergedSnapAt(idx);
        }
        const s = root.procHistSnaps;
        if (!s || s.length === 0)
            return null;
        const idx = s.length - graph._pointCount() + graph.hoveredIndex;
        return (idx >= 0 && idx < s.length) ? s[idx] : null;
    }

    // Header ("N ago * peak ...") formatter: a hovered line's own override
    // (only GPU's VRAM line sets one -- its peak-selection value is MB, not
    // the graph's %-utilisation y-axis unit) beats the pill-level one
    // (temp only, same reasoning), beats the graph's own y-axis formatter
    // (correct for every net/disk/mem/gpu-util line and for the merged
    // view, since those all observe() the same value the graph plots).
    readonly property var _hoverValueFmt: root._hoveredSeriesEntry?.headerFmt ?? root.procHistHeaderFmt ?? root.yAxisFormatter

    function _fmtAgo(secs) {
        if (secs < 60) return Math.round(secs) + "s ago";
        if (secs < 3600) return Math.round(secs / 60) + "m ago";
        if (secs < 86400) return (secs / 3600).toFixed(1) + "h ago";
        return (secs / 86400).toFixed(1) + "d ago";
    }

    // Shared column widths for every "Top processes" table (both the
    // `sections`/GPU-per-section shape and the plain `topProcs` shape) --
    // titled column headers instead of a single generic heading + purely
    // positional text (request 2026-09-06). "executable" (name + sysmond's
    // cmdline-tail/cwd detail, merged into one string) is Layout.fillWidth
    // instead of a fixed width -- a separate detail column used to go
    // `visible: false` when empty, which RowLayout excludes from the row
    // entirely, shifting pid/value left (reported in the memory panel,
    // 2026-09-05). Merging avoids that failure mode in every panel instead
    // of just patching it. "util%" is only ever populated for GPU rows
    // (ProcEntry::util_pct is 0 for cpu/mem/net/disk, which have no
    // equivalent per-process metric), so only the `sections` table includes
    // that column.
    readonly property real procPidW: 42
    readonly property real procUtilW: 34
    readonly property real procValueW: 56

    // Time-range toggle row, shown only when tierCodes is non-empty --
    // Bar.qml wires this up for the 5 sysmond-backed metrics (net/cpu/mem/
    // disk/temp); media/calendar leave it empty and get no row.
    property var tierCodes: []
    property var tierLabels: ({})
    property string tier: "10m"
    signal tierRequested(string code)

    // x-axis (time) ticks for the current tier -- span/step mirror
    // ~/.config/hypr/sysmon/src/lib.rs's Tier::span_secs exactly (the graph's
    // fixed width represents exactly one tier's span, oldest sample at the
    // left edge and "now" at the right -- see Graph.qml's downsample()), so
    // these have to be kept in sync with that table the same way
    // SysmonSvc.qml's tierCodes/tierLabels already duplicate it rather than
    // importing it. step divides span evenly for every tier below.
    readonly property var xAxisTickInfo: ({
        "10m": { span: 600,       step: 120,     div: 60,      unit: "m" },
        "30m": { span: 1800,      step: 300,     div: 60,      unit: "m" },
        "6h":  { span: 21600,     step: 3600,    div: 3600,    unit: "h" },
        "7d":  { span: 604800,    step: 86400,   div: 86400,   unit: "d" },
        "7w":  { span: 4233600,   step: 604800,  div: 604800,  unit: "w" },
        "7mo": { span: 18144000,  step: 2592000, div: 2592000, unit: "mo" },
    })
    readonly property var xAxisTicks: {
        const info = root.xAxisTickInfo[root.tier];
        if (!info)
            return [];
        const ticks = [];
        for (let ago = 0; ago <= info.span; ago += info.step) {
            ticks.push({
                fraction: 1 - ago / info.span,
                label: ago === 0 ? qsTr("now") : ((ago / info.div) + info.unit),
            });
        }
        return ticks;
    }

    property bool expanded: false
    // Set by a click on the pill (or Bar.qml's IpcHandler, for the mod+t
    // style keybind toggles) -- while pinned, hovering off no longer closes
    // the panel; only clicking again (or the keybind again) does.
    property bool pinned: false

    // "Top processes" no longer streams continuously in the background
    // (2026-09-05 on-demand panel data) -- sysmond only starts collecting
    // it once this panel actually opens, so there's a real gap (nethogs/
    // nvidia-smi pmon spawning, or a couple of sample_loop ticks to build
    // a delta baseline) before the first real batch arrives. Rather than
    // the whole table popping into existence once that arrives (a layout
    // jump, reported 2026-09-06: "may get confusing"), it shows up
    // immediately as 10 placeholder rows (top_n(...) never returns more
    // than that server-side, so 10 is always a safe reserved size) that
    // melt into the real, correctly-sized list the instant data lands.
    // Reset on every fresh open so a reopen shows placeholders again
    // rather than briefly reusing whatever the panel showed last time.
    // `sectionsEverArrived` is keyed by section label since the GPU pill's
    // two sections (iGPU/dGPU) can arrive at very different times --
    // Intel's is nearly instant (just gates an already-running loop's
    // ranking step), NVIDIA's waits on nvidia-smi pmon to spawn.
    property bool topProcsEverArrived: false
    property var sectionsEverArrived: ({})
    onExpandedChanged: {
        if (expanded) {
            topProcsEverArrived = false;
            sectionsEverArrived = {};
        }
    }
    onTopProcsChanged: {
        if (root.topProcs.length > 0)
            root.topProcsEverArrived = true;
    }
    onSectionsChanged: {
        for (const s of root.sections) {
            if ((s.procs ?? []).length > 0 && !root.sectionsEverArrived[s.label]) {
                const updated = Object.assign({}, root.sectionsEverArrived);
                updated[s.label] = true;
                root.sectionsEverArrived = updated;
            }
        }
    }
    readonly property bool hovered: hoverArea.containsMouse || expandPanel.hovered
    // Bar.qml reads this to size the window; 0 when collapsed.
    readonly property real overflowHeight: expandPanel.height
    // Bar.qml reads this to lay out multiple simultaneously-open panels
    // side by side instead of each self-positioning under its own pill
    // (which overlaps once more than one is expanded at once).
    readonly property real panelWidth: expandPanel.width
    // Set by Bar.qml when coordinating a multi-panel layout, so several
    // open panels stack side by side instead of overlapping. Both in
    // Bar.qml's own root coordinate space, since this pill lives inside
    // rightRow and doesn't know its own absolute position otherwise.
    // targetRight NaN falls back to this pill's own default (directly
    // below itself, right-aligned to its own right edge).
    property real groupX: 0
    property real targetRight: NaN
    // Same idea, vertically -- Bar.qml's graph widgets use this to stack
    // into multiple rows once too many are open to fit one row's width.
    // targetY NaN falls back to this pill's own default (directly below
    // itself).
    property real groupY: 0
    property real targetY: NaN
    // Bar.qml's graph widgets shrink this as more of them are open (and
    // widen it when only one/few are) instead of a fixed width, so the
    // panel(s) actually fit the screen they're on.
    property real expandWidth: 480

    onHoveredChanged: {
        if (hovered) {
            hideTimer.stop();
            expanded = true;
        } else if (!pinned) {
            hideTimer.restart();
        }
    }

    // 0, not a real debounce delay -- a bare `expanded = false` on hover-out
    // still works, but going through requestAnimationFrame-ish next-tick
    // timing here avoids a same-frame close+reopen flicker if the pointer
    // is exactly on the pill/panel boundary for an instant. Closes on the
    // very next event loop tick either way, i.e. instantly from a human
    // perspective -- the previous 250ms was what let sweeping the mouse
    // across several pills leave multiple panels open at once.
    Timer {
        id: hideTimer
        interval: 0
        onTriggered: root.expanded = false
    }

    // Click / keybind toggle (Bar.qml's IpcHandler calls this too). Branches
    // on `pinned`, not `expanded` -- hovering the pill already sets
    // `expanded = true` on its own, so a click while hovering would
    // otherwise always land on the "close" branch and the panel could never
    // be pinned open (reported 2026-08-29). It's still authoritative over
    // the current visible state: toggling a panel closed closes it NOW even
    // if the pointer is sitting on the pill or the panel (the old
    // `else if (!hovered)` guard made the keypress do nothing until the
    // mouse moved away -- reported 2026-08-29). Moving the pointer off and
    // back on can still reopen it via hover; that's a separate path.
    //
    // Claims real keyboard focus on open via forceActiveFocus() -- see
    // Keys.onPressed below and shell.qml's HyprlandFocusGrab (the same
    // mechanism the calendar/media panels use). QML only lets one item
    // hold focus within a scope at a time, so this doubles as "whichever
    // panel was opened/clicked last" tracking -- no separate bookkeeping
    // needed, unlike the old Hyprland-submap version of this (2026-08-29).
    function togglePin(): void {
        hideTimer.stop();
        if (pinned) {
            pinned = false;
            expanded = false;
        } else {
            pinned = true;
            expanded = true;
            forceActiveFocus();
        }
    }

    // 1-6 jumps straight to a tier, left/right steps by one -- left towards
    // *bigger* periods (10m -> ... -> 7mo), right towards smaller, matching
    // GraphPill's tierCodes ordering. Escape closes, same as the calendar/
    // media panels. Only live while this pill actually holds keyboard focus
    // (forceActiveFocus() above, and shell.qml only grants the *window*
    // real keyboard input while at least one panel is expanded) -- replaces
    // the old graph_nav Hyprland submap, which could only ever act on one
    // widget at a time and regularly desynced from which panels were
    // actually open (reported 2026-08-29).
    Keys.onPressed: event => {
        if (root.tierCodes.length === 0)
            return;
        const idx = root.tierCodes.indexOf(root.tier);
        if (event.key >= Qt.Key_1 && event.key <= Qt.Key_6) {
            const i = event.key - Qt.Key_1;
            if (i < root.tierCodes.length) {
                root.tierRequested(root.tierCodes[i]);
                event.accepted = true;
            }
        } else if (event.key === Qt.Key_Left) {
            if (idx >= 0 && idx < root.tierCodes.length - 1)
                root.tierRequested(root.tierCodes[idx + 1]);
            event.accepted = true;
        } else if (event.key === Qt.Key_Right) {
            if (idx > 0)
                root.tierRequested(root.tierCodes[idx - 1]);
            event.accepted = true;
        } else if (event.key === Qt.Key_Escape) {
            root.togglePin();
            event.accepted = true;
        }
    }

    implicitWidth: compactRow.implicitWidth + Theme.pillPadH * 2
    implicitHeight: Theme.barHeight - 10
    width: implicitWidth
    height: implicitHeight

    color: Theme.bgAlpha
    border.color: Theme.border
    border.width: 1
    radius: Theme.rounding

    Row {
        id: compactRow
        anchors.centerIn: parent
        spacing: 4

        Text {
            text: root.icon
            font.family: Theme.iconFontFamily
            font.pixelSize: root.iconPixelSize
            color: root.gradedColor
            anchors.verticalCenter: parent.verticalCenter
        }

        Text {
            text: root.compactText
            font.family: Theme.fontFamily
            font.pixelSize: root.fontSize
            color: root.gradedColor
            // compactTextWidth pins a minimum so the pill doesn't jitter on
            // routine value changes, but content wider than it (a byte rate
            // that grew a unit, a GPU hitting 100%) still expands the pill
            // rather than clipping. Right-aligned so the value sits flush
            // against the pill's trailing edge -- icon leads on the left
            // (see above), value trails on the right, any padding slack
            // falls in between instead of next to either one.
            width: root.compactTextWidth > 0 ? Math.max(root.compactTextWidth * root.fontSize / Theme.fontSize, implicitWidth) : implicitWidth
            horizontalAlignment: Text.AlignRight
            anchors.verticalCenter: parent.verticalCenter
        }

        Rectangle {
            visible: root.secondaryText.length > 0 && root.secondaryDivider
            width: 1
            height: parent.height * 0.6
            anchors.verticalCenter: parent.verticalCenter
            color: Theme.border
        }

        // Divider suppressed (secondaryDivider: false): keep an equivalent
        // gap so the primary and secondary readings stay visually separated.
        Item {
            visible: root.secondaryText.length > 0 && !root.secondaryDivider
            width: 2
            height: 1
        }

        // Secondary icon is optional: a reading that's genuinely a
        // different metric (e.g. swap next to memory) gets its own glyph;
        // one that's just another view of the primary metric (e.g. disk
        // usage % next to disk I/O) leans on the pill's primary icon
        // instead and only shows its text here.
        Text {
            visible: root.secondaryIcon.length > 0
            text: root.secondaryIcon
            font.family: Theme.iconFontFamily
            font.pixelSize: root.fontSize
            color: root.secondaryColor
            anchors.verticalCenter: parent.verticalCenter
        }

        Text {
            visible: root.secondaryText.length > 0
            text: root.secondaryText
            font.family: Theme.fontFamily
            font.pixelSize: root.fontSize
            color: root.secondaryColor
            anchors.verticalCenter: parent.verticalCenter
        }
    }

    MouseArea {
        id: hoverArea
        anchors.fill: parent
        hoverEnabled: true
        cursorShape: Qt.PointingHandCursor
        onClicked: root.togglePin()
    }

    // Overlay child, not in-flow: extends below root's own bounds without
    // affecting the row layout it sits in. No height animation -- animating
    // this resizes the actual layer-shell window every frame (via Bar.qml's
    // totalHeight), which was visibly choppy.
    Rectangle {
        id: expandPanel

        readonly property bool hovered: expandMouseArea.containsMouse

        y: isNaN(root.targetY) ? (root.height + 6) : (root.targetY - root.groupY - root.y)
        x: isNaN(root.targetRight) ? (root.width - width) : (root.targetRight - width - root.groupX - root.x)
        width: root.expandWidth
        height: root.expanded ? content.implicitHeight + 24 : 0
        visible: height > 0
        clip: true

        color: Theme.bgAlpha
        border.color: Theme.border
        border.width: 1
        radius: Theme.rounding

        MouseArea {
            id: expandMouseArea
            anchors.fill: parent
            hoverEnabled: true
            acceptedButtons: Qt.AllButtons
            onWheel: wheel => wheel.accepted = true
        }

        Column {
            id: content
            x: 12
            y: 12
            width: parent.width - 24
            spacing: 8

            Item {
                width: parent.width
                height: titleText.implicitHeight

                Text {
                    id: titleText
                    anchors.left: parent.left
                    text: root.title
                    color: Theme.text
                    font.family: Theme.fontFamily
                    font.pixelSize: Theme.fontSize
                    font.bold: true
                }

                Text {
                    anchors.right: parent.right
                    text: root.valueLabel
                    color: Theme.textDim
                    font.family: Theme.fontFamily
                    font.pixelSize: Theme.fontSize
                }
            }

            Row {
                id: graphRow
                width: parent.width
                height: 300
                spacing: 6

                // Y-axis: labels at the same fractions of maxValue Graph's
                // height maps 0..1 to, so "what height corresponds to what
                // value" is readable directly off the graph instead of only
                // knowing the single top-of-scale number. Width sized off
                // the widest label (maxValue's, formatted) rather than a
                // fixed guess -- disk/net's byte-rate strings ("12.3 MB/s")
                // ran past a fixed 38px and got clipped by expandPanel's
                // clip:true (reported 2026-08-29).
                Item {
                    id: yAxis
                    width: Math.max(30, yAxisMetrics.width + 6)
                    height: parent.height

                    TextMetrics {
                        id: yAxisMetrics
                        font.family: Theme.fontFamily
                        font.pixelSize: Theme.fontSize - 4
                        text: root.yAxisFormatter(root.maxValue)
                    }

                    Repeater {
                        model: root.gridFractions

                        Text {
                            required property real modelData
                            y: (1 - modelData) * (yAxis.height - implicitHeight)
                            anchors.right: yAxis.right
                            text: root.yAxisFormatter(modelData * root.maxValue)
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 4
                        }
                    }
                }

                Graph {
                    id: graph
                    width: parent.width - yAxis.width - parent.spacing
                        - (rightAxis.visible ? rightAxis.width + parent.spacing : 0)
                    height: parent.height
                    series: root.mode === "single" ? root.series : []
                    seriesList: root.mode === "overlay" ? root.seriesList : []
                    sampleSeq: root.sampleSeq
                    maxValue: root.maxValue
                    color1: root.color1
                    fillOverlay: root.fillOverlay
                    secondaryOnTop: root.secondaryOnTop
                    lineWidth: root.lineWidth
                    lineHoverHighlight: root.lineHoverHighlight

                    // Faint vertical marker at the cursor while the hover
                    // tooltip is up -- shows which slice of the graph the
                    // top-process list belongs to.
                    Rectangle {
                        visible: root.hoverTipActive
                        x: Math.round(graph.hoveredPixelX)
                        y: 0
                        width: 1
                        height: graph.height
                        color: Theme.text
                        opacity: 0.28
                    }
                }

                // Right axis (see `rightAxisFormatter`'s own comment) --
                // same layout recipe as `yAxis` (label per grid fraction,
                // width sized off the 100% row, its own widest), mirrored
                // to the graph's other side. Entirely absent -- not just
                // empty -- when unset, so every other pill's graph keeps
                // its full width; Row skips invisible children in layout.
                Item {
                    id: rightAxis
                    visible: !!root.rightAxisFormatter
                    width: visible ? Math.max(30, rightAxisMetrics.width + 6) : 0
                    height: parent.height

                    TextMetrics {
                        id: rightAxisMetrics
                        font.family: Theme.fontFamily
                        font.pixelSize: Theme.fontSize - 4
                        text: root.rightAxisFormatter ? root.rightAxisFormatter(1.0) : ""
                    }

                    Repeater {
                        model: root.rightAxisFormatter ? root.gridFractions : []

                        Text {
                            required property real modelData
                            y: (1 - modelData) * (rightAxis.height - implicitHeight)
                            anchors.left: rightAxis.left
                            text: root.rightAxisFormatter(modelData)
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 4
                        }
                    }
                }
            }

            // X-axis: time-ago labels under the graph area only (offset past
            // yAxis, same width as Graph itself). x interpolates each label
            // from left-aligned at fraction 0 (oldest sample) to
            // right-aligned at fraction 1 ("now") so nothing overhangs
            // either edge of the panel.
            Item {
                width: parent.width
                height: Theme.fontSize

                Item {
                    x: yAxis.width + graphRow.spacing
                    width: graph.width
                    height: parent.height

                    Repeater {
                        model: root.xAxisTicks

                        Text {
                            required property var modelData
                            x: modelData.fraction * (parent.width - implicitWidth)
                            text: modelData.label
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 4
                        }
                    }
                }
            }

            // Legend, wrapping across as many lines as it needs -- directly
            // under the graph's x-axis. Own line above the tier buttons
            // unless `legendSharesTierLine` (see below).
            Flow {
                width: parent.width
                spacing: 10
                visible: root.legendItems.length > 0 && !root.legendSharesTierLine

                Repeater {
                    // `legendItems.length`, not `legendItems` itself
                    // (request 2026-09-27: "tooltip over cpu label
                    // disappears after a while") -- `legendItems` is a
                    // fresh array every time any watt reading it embeds
                    // updates (every incoming sample, ~1/sec), and a plain
                    // JS-array model gives Repeater no way to tell "same
                    // rows, new values" from "all-new rows": it destroys
                    // and recreates every delegate on ANY change. That
                    // silently killed this row's HoverHandler mid-hover --
                    // a freshly created handler doesn't know the cursor
                    // was already sitting over it, so the tooltip vanished
                    // without a real mouse-leave. An integer model instead
                    // only changes (so only reallocates) when the ROW
                    // COUNT changes, never on a value update -- `modelData`
                    // below reads live off `root.legendItems[index]`
                    // instead of being handed a frozen copy, still fully
                    // reactive, but through a delegate that now persists.
                    model: root.legendItems.length

                    Row {
                        id: legendRow
                        spacing: 5
                        required property int index
                        readonly property var modelData: root.legendItems[index]
                        // Matched by name against whichever line is under
                        // the cursor (request 2026-09-10) -- see
                        // Graph.hoveredLegendName's own comment for why
                        // name, not index (net/disk's rx+tx share one
                        // legend row and one name).
                        readonly property bool hovered: legendRow.modelData.name === graph.hoveredLegendName

                        // `desc` tooltip (see `legendItems`' own comment) --
                        // a HoverHandler rather than a MouseArea since it
                        // needs no `anchors.fill` (disallowed on a direct
                        // Row child, which manages its children's x itself)
                        // to cover the row: a pointer handler isn't an Item
                        // Row has to lay out, it just hit-tests its parent's
                        // existing bounds.
                        HoverHandler {
                            id: legendHover
                            onHoveredChanged: {
                                if (hovered && legendRow.modelData.desc)
                                    root._legendHoverDesc = legendRow.modelData.desc;
                                else
                                    root._legendHoverDesc = "";
                            }
                        }

                        // Keeps `_legendHoverPos` tracking the actual
                        // cursor (request 2026-09-27: "appear over the
                        // cursor instead of on the side") rather than a
                        // one-shot corner captured on hover-enter -- a
                        // `Binding` re-evaluates live as `point.position`
                        // moves, `onHoveredChanged` above only fires once
                        // per enter/exit.
                        Binding {
                            target: root
                            property: "_legendHoverPos"
                            when: legendHover.hovered
                            value: legendRow.mapToItem(root, legendHover.point.position.x, legendHover.point.position.y)
                        }

                        // `dash: true` (2026-09-27, CPU pill's power lines)
                        // swaps the usual filled-square swatch for a
                        // dashed-line one, matching how the line itself
                        // actually renders on the graph -- Row skips
                        // invisible children in layout, so only one of
                        // these two ever takes up space.
                        Row {
                            visible: !!legendRow.modelData.dash
                            anchors.verticalCenter: parent.verticalCenter
                            spacing: 2
                            Repeater {
                                model: 3
                                Rectangle {
                                    width: 3
                                    height: 2
                                    radius: 1
                                    color: legendRow.modelData.color
                                }
                            }
                        }

                        Rectangle {
                            visible: !legendRow.modelData.dash
                            width: 9
                            height: 9
                            radius: 2
                            anchors.verticalCenter: parent.verticalCenter
                            color: legendRow.modelData.color
                        }

                        Text {
                            text: legendRow.modelData.name
                            color: legendRow.hovered ? Theme.text : Theme.textDim
                            font.bold: legendRow.hovered
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 2
                        }

                        // Optional extra column (2026-09-19, CPU pill's
                        // watt readout) -- the legend line itself plots a
                        // normalized percent, not the metric's real unit
                        // (see cpuPowerLines' own comment on why), so a
                        // legend entry that wants to show the actual
                        // number sets `value`; every other pill's legend
                        // items leave it unset and get nothing extra.
                        Text {
                            visible: !!legendRow.modelData.value
                            text: legendRow.modelData.value ?? ""
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 2
                        }
                    }
                }
            }

            // Time-range toggle on its own line below the legend, hard
            // right, so a long legend never squeezes it -- unless
            // `legendSharesTierLine`, where the combined row below does
            // both jobs instead.
            Row {
                anchors.right: parent.right
                spacing: 6
                layoutDirection: Qt.RightToLeft
                visible: root.tierCodes.length > 0 && !root.legendSharesTierLine

                Repeater {
                    model: root.tierCodes

                    Rectangle {
                        id: tierBtn
                        required property string modelData
                        readonly property bool active: modelData === root.tier

                        width: tierLabel.implicitWidth + 10
                        height: tierLabel.implicitHeight + 4
                        radius: Theme.rounding - 4
                        color: active ? Theme.cyan : "transparent"
                        border.color: Theme.border
                        border.width: active ? 0 : 1

                        Text {
                            id: tierLabel
                            anchors.centerIn: parent
                            text: tierBtn.modelData
                            color: tierBtn.active ? Theme.bg : Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 3
                        }

                        MouseArea {
                            anchors.fill: parent
                            cursorShape: Qt.PointingHandCursor
                            onClicked: root.tierRequested(tierBtn.modelData)
                        }
                    }
                }
            }

            // `legendSharesTierLine` variant: legend left, tier buttons
            // hard right, both on one row -- same two blocks as above,
            // just combined into a single line instead of stacked. Kept as
            // a separate duplicated block (rather than reparenting the
            // same items) since QML can't cleanly toggle an item between
            // two different layout parents at runtime.
            Item {
                width: parent.width
                height: Math.max(legendFlow2.implicitHeight, tierRow2.height)
                visible: root.legendSharesTierLine && (root.legendItems.length > 0 || root.tierCodes.length > 0)

                Flow {
                    id: legendFlow2
                    anchors.left: parent.left
                    anchors.right: tierRow2.left
                    anchors.rightMargin: 10
                    spacing: 10

                    Repeater {
                        // See the other legend block's own comment on why
                        // this is `.length`, not the array itself.
                        model: root.legendItems.length

                        Row {
                            id: legendRow2
                            spacing: 5
                            required property int index
                            readonly property var modelData: root.legendItems[index]
                            readonly property bool hovered: legendRow2.modelData.name === graph.hoveredLegendName

                            // See the other legend block's own comment on
                            // `desc` -- same tooltip, same reasoning.
                            HoverHandler {
                                id: legendHover2
                                onHoveredChanged: {
                                    if (hovered && legendRow2.modelData.desc)
                                        root._legendHoverDesc = legendRow2.modelData.desc;
                                    else
                                        root._legendHoverDesc = "";
                                }
                            }

                            // See the other legend block's own comment on
                            // the position `Binding` -- same live cursor
                            // tracking, same reasoning.
                            Binding {
                                target: root
                                property: "_legendHoverPos"
                                when: legendHover2.hovered
                                value: legendRow2.mapToItem(root, legendHover2.point.position.x, legendHover2.point.position.y)
                            }

                            // See the other legend block's own comment on
                            // `dash` -- same swap, same reasoning.
                            Row {
                                visible: !!legendRow2.modelData.dash
                                anchors.verticalCenter: parent.verticalCenter
                                spacing: 2
                                Repeater {
                                    model: 3
                                    Rectangle {
                                        width: 3
                                        height: 2
                                        radius: 1
                                        color: legendRow2.modelData.color
                                    }
                                }
                            }

                            Rectangle {
                                visible: !legendRow2.modelData.dash
                                width: 9
                                height: 9
                                radius: 2
                                anchors.verticalCenter: parent.verticalCenter
                                color: legendRow2.modelData.color
                            }

                            Text {
                                text: legendRow2.modelData.name
                                color: legendRow2.hovered ? Theme.text : Theme.textDim
                                font.bold: legendRow2.hovered
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 2
                            }

                            // Extra column -- see the other legend block's
                            // own comment on `value`.
                            Text {
                                visible: !!legendRow2.modelData.value
                                text: legendRow2.modelData.value ?? ""
                                color: Theme.textDim
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 2
                            }
                        }
                    }
                }

                Row {
                    id: tierRow2
                    anchors.right: parent.right
                    spacing: 6
                    layoutDirection: Qt.RightToLeft

                    Repeater {
                        model: root.tierCodes

                        Rectangle {
                            id: tierBtn2
                            required property string modelData
                            readonly property bool active: modelData === root.tier

                            width: tierLabel2.implicitWidth + 10
                            height: tierLabel2.implicitHeight + 4
                            radius: Theme.rounding - 4
                            color: active ? Theme.cyan : "transparent"
                            border.color: Theme.border
                            border.width: active ? 0 : 1

                            Text {
                                id: tierLabel2
                                anchors.centerIn: parent
                                text: tierBtn2.modelData
                                color: tierBtn2.active ? Theme.bg : Theme.textDim
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 3
                            }

                            MouseArea {
                                anchors.fill: parent
                                cursorShape: Qt.PointingHandCursor
                                onClicked: root.tierRequested(tierBtn2.modelData)
                            }
                        }
                    }
                }
            }

            // Plain name/value rows (memory pill's swap in/out readout) --
            // same key/value look as one `sections` entry's rows, but no
            // title and no process sub-table, and it sits above the plain
            // topProcs table below rather than replacing it.
            Column {
                width: parent.width
                spacing: 3
                visible: root.detailRows.length > 0

                Rectangle {
                    width: parent.width
                    height: 1
                    color: Theme.border
                }

                Repeater {
                    model: root.detailRows

                    Item {
                        required property var modelData
                        width: parent.width
                        height: rowName.implicitHeight

                        Text {
                            id: rowName
                            anchors.left: parent.left
                            anchors.baseline: rowValue.baseline
                            text: parent.modelData.name
                            color: Theme.text
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 1
                        }

                        Text {
                            id: rowValue
                            anchors.right: parent.right
                            text: parent.modelData.value
                            color: Theme.text
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 1
                        }
                    }
                }
            }

            // One titled block per section (GPU pill: one per GPU) -- its
            // detail rows, then its own process table under a dim
            // sub-heading, all under a single bold label.
            Repeater {
                model: root.sections

                Column {
                    id: section
                    required property var modelData
                    width: parent.width
                    spacing: 3
                    visible: (modelData.rows ?? []).length > 0 || (modelData.procs ?? []).length > 0

                    Rectangle {
                        width: parent.width
                        height: 1
                        color: Theme.border
                    }

                    Text {
                        text: section.modelData.label ?? ""
                        visible: text.length > 0
                        color: Theme.text
                        font.family: Theme.fontFamily
                        font.pixelSize: Theme.fontSize - 1
                        font.bold: true
                        topPadding: 3
                    }

                    Repeater {
                        model: section.modelData.rows ?? []

                        Item {
                            required property var modelData
                            width: parent.width
                            height: detailName.implicitHeight

                            // Detail keys (Memory / Frequency / VRAM / ...)
                            // read at full text colour and the value's size
                            // so they stand out from the dim "Top processes"
                            // sub-heading below.
                            Text {
                                id: detailName
                                anchors.left: parent.left
                                anchors.baseline: detailValue.baseline
                                text: parent.modelData.name
                                color: Theme.text
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 1
                            }

                            Text {
                                id: detailValue
                                anchors.right: parent.right
                                text: parent.modelData.value
                                color: Theme.text
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 1
                            }
                        }
                    }

                    // A faint, stubby, left-aligned rule between this
                    // section's detail keys and its process table -- lighter
                    // and much shorter than the full-width divider that
                    // separates whole sections, so it reads as a minor
                    // in-section break rather than a new section.
                    Rectangle {
                        width: 90
                        height: 1
                        color: Theme.border
                        opacity: 0.4
                        // No longer gated on procs.length > 0 -- the table
                        // below now always reserves its placeholder rows
                        // once this section is showing at all (see
                        // topProcsEverArrived's own comment).
                        visible: (section.modelData.rows ?? []).length > 0
                    }

                    // Column headers -- the "Top processes" sub-heading now
                    // lives in this row's first cell instead of its own
                    // line above (request 2026-09-05: the process column
                    // doesn't need its own "exe" label, so the freed cell
                    // takes the sub-heading text and the whole table shifts
                    // up by that line). It stays visually distinct from the
                    // plain column labels beside it by size alone (-2 vs
                    // -4). "util%" only appears here (not on the plain
                    // topProcs table below) since it's only ever populated
                    // for GPU rows.
                    RowLayout {
                        width: parent.width
                        spacing: 6

                        Text {
                            text: qsTr("Top processes")
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 2
                            font.italic: true
                            Layout.fillWidth: true
                        }
                        Text {
                            text: qsTr("util")
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 4
                            font.italic: true
                            horizontalAlignment: Text.AlignRight
                            Layout.preferredWidth: root.procUtilW
                        }
                        Text {
                            text: qsTr("pid")
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 4
                            font.italic: true
                            horizontalAlignment: Text.AlignRight
                            Layout.preferredWidth: root.procPidW
                        }
                        Text {
                            text: (section.modelData.procUnit ?? "").trim()
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 4
                            font.italic: true
                            horizontalAlignment: Text.AlignRight
                            Layout.preferredWidth: root.procValueW
                        }
                    }

                    Repeater {
                        id: sectionProcRepeater
                        readonly property bool everArrived: !!root.sectionsEverArrived[section.modelData.label]
                        readonly property var procs: section.modelData.procs ?? []
                        // Placeholder rows (blank) until this section's own
                        // data has arrived at least once since the panel
                        // opened, then sized to the real (possibly under
                        // 10) list from then on.
                        model: everArrived ? procs.length : 10

                        RowLayout {
                            required property int index
                            readonly property var entry: sectionProcRepeater.procs[index]
                            width: parent.width
                            spacing: 6

                            Text {
                                text: entry ? (entry.detail ? entry.name + " " + entry.detail : entry.name) : ""
                                color: Theme.text
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 3
                                elide: Text.ElideRight
                                Layout.fillWidth: true
                            }
                            Text {
                                text: entry ? (entry.util_pct > 0 ? Math.round(entry.util_pct) + "%" : "--") : ""
                                color: Theme.textDim
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 3
                                horizontalAlignment: Text.AlignRight
                                Layout.preferredWidth: root.procUtilW
                            }
                            Text {
                                text: entry ? String(entry.pid) : ""
                                color: Theme.muted
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 4
                                horizontalAlignment: Text.AlignRight
                                Layout.preferredWidth: root.procPidW
                            }
                            Text {
                                text: entry ? entry.value.toFixed(1) : ""
                                color: Theme.textDim
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 3
                                horizontalAlignment: Text.AlignRight
                                Layout.preferredWidth: root.procValueW
                            }
                        }
                    }
                }
            }

            Column {
                width: parent.width
                spacing: 4
                visible: root.usageItems.length > 0

                Rectangle {
                    width: parent.width
                    height: 1
                    color: Theme.border
                }

                Repeater {
                    model: root.usageItems

                    // Name on its own full-width line above the bar, not
                    // sharing a row with it -- a fixed-width elided name
                    // column cut off longer mount paths (e.g. an rclone
                    // remote's real target dir), reported 2026-08-31.
                    Column {
                        id: usageItem
                        required property var modelData
                        width: parent.width
                        spacing: 2

                        Rectangle {
                            visible: !!usageItem.modelData.header
                            width: parent.width
                            height: visible ? 1 : 0
                            color: Theme.border
                        }

                        Text {
                            width: parent.width
                            topPadding: usageItem.modelData.header ? 4 : 0
                            font.bold: !!usageItem.modelData.header
                            font.capitalization: usageItem.modelData.header ? Font.AllUppercase : Font.MixedCase
                            font.letterSpacing: usageItem.modelData.header ? 1 : 0
                            text: usageItem.modelData.name
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 2
                            // Wraps instead of eliding -- a fixed-width
                            // column cutting off longer mount paths was the
                            // complaint (2026-08-31); WrapAnywhere (not
                            // Wrap) since a path has no spaces to break on.
                            wrapMode: Text.WrapAnywhere
                        }

                        Row {
                            width: parent.width
                            spacing: 6
                            visible: !usageItem.modelData.header

                            Rectangle {
                                id: usageBarBg
                                width: parent.width - usageValue.width - parent.spacing
                                height: 8
                                anchors.verticalCenter: parent.verticalCenter
                                radius: 3
                                color: Theme.bgAlpha
                                border.color: Theme.border
                                border.width: 1

                                Rectangle {
                                    height: parent.height
                                    width: Math.max(0, Math.min(1, usageItem.modelData.pcent / 100)) * parent.width
                                    radius: parent.radius
                                    color: usageItem.modelData.color ?? Theme.rampColor(usageItem.modelData.pcent / 100)
                                }
                            }

                            Text {
                                id: usageValue
                                width: usageItem.modelData.label ? 104 : 32
                                anchors.verticalCenter: parent.verticalCenter
                                horizontalAlignment: Text.AlignRight
                                text: usageItem.modelData.label ?? (Math.round(usageItem.modelData.pcent) + "%")
                                color: Theme.textDim
                                font.family: Theme.fontFamily
                                font.pixelSize: Theme.fontSize - 2
                            }
                        }
                    }
                }
            }

            // Single process table (net/cpu/mem/disk/temp). The GPU pill
            // uses `sections` above instead (root.sections.length === 0
            // excludes it here, rather than gating on topProcs.length like
            // before, so this table shows its placeholder rows immediately
            // on open instead of waiting for topProcs' first real batch --
            // see topProcsEverArrived's own comment).
            Column {
                width: parent.width
                spacing: 3
                visible: root.expanded && root.sections.length === 0

                Rectangle {
                    width: parent.width
                    height: 1
                    color: Theme.border
                }

                // Column headers -- topLabel ("Top processes" / "top CPU
                // users") now lives in this row's first cell instead of its
                // own line above (request 2026-09-05: the process column
                // doesn't need its own "exe" label, so the freed cell takes
                // the heading text and the whole table shifts up by that
                // line). It stays visually distinct from the plain pid/
                // value labels beside it by size alone (-2 vs -3).
                RowLayout {
                    width: parent.width
                    spacing: 6

                    Text {
                        text: root.topLabel
                        color: Theme.textDim
                        font.family: Theme.fontFamily
                        font.pixelSize: Theme.fontSize - 2
                        font.italic: true
                        Layout.fillWidth: true
                    }
                    Text {
                        text: qsTr("pid")
                        color: Theme.textDim
                        font.family: Theme.fontFamily
                        font.pixelSize: Theme.fontSize - 3
                        font.italic: true
                        horizontalAlignment: Text.AlignRight
                        Layout.preferredWidth: root.procPidW
                    }
                    Text {
                        text: root.topUnit.trim()
                        color: Theme.textDim
                        font.family: Theme.fontFamily
                        font.pixelSize: Theme.fontSize - 3
                        font.italic: true
                        horizontalAlignment: Text.AlignRight
                        Layout.preferredWidth: root.procValueW
                    }
                }

                Repeater {
                    // Placeholder rows (blank) until topProcs' first real
                    // batch has arrived since the panel opened, then sized
                    // to the real (possibly under 10) list from then on --
                    // see topProcsEverArrived's own comment.
                    model: root.topProcsEverArrived ? root.topProcs.length : 10

                    RowLayout {
                        required property int index
                        readonly property var entry: root.topProcs[index]
                        width: parent.width
                        spacing: 6

                        // Name plus sysmond's per-process hint (cmdline
                        // tail + cwd) in one column -- "claude" alone is
                        // useless when 8 of the top 10 are claude. Merged
                        // into a single fillWidth Text (rather than a
                        // separate detail column) so an empty detail can't
                        // make Layout exclude a column and shift pid/value
                        // left (reported in the memory panel, 2026-09-05).
                        Text {
                            text: entry ? (entry.detail ? entry.name + " " + entry.detail : entry.name) : ""
                            color: Theme.text
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 1
                            elide: Text.ElideRight
                            Layout.fillWidth: true
                        }

                        Text {
                            text: entry ? String(entry.pid) : ""
                            color: Theme.muted
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 2
                            horizontalAlignment: Text.AlignRight
                            Layout.preferredWidth: root.procPidW
                        }

                        Text {
                            text: entry ? entry.value.toFixed(1) : ""
                            color: Theme.textDim
                            font.family: Theme.fontFamily
                            font.pixelSize: Theme.fontSize - 1
                            horizontalAlignment: Text.AlignRight
                            Layout.preferredWidth: root.procValueW
                        }
                    }
                }
            }
        }

    }

    // Legend-row tooltip (request 2026-09-27, CPU pill's Power/Platform
    // labels) -- plain explanatory text for a legend entry that sets
    // `desc` (see `legendItems`' own comment). `_legendHoverPos` tracks the
    // live cursor position (see the `Binding`s next to each row's
    // HoverHandler above), and this centers on it horizontally, just
    // ABOVE it vertically -- "over the cursor" per request 2026-09-27
    // ("appear over the cursor instead of on the side"), without the box
    // sitting directly on top of the pointer and blocking it. `parent:
    // root` for the same reason as `hoverTip` below -- escapes
    // `expandPanel`'s `clip: true`.
    //
    // BUG FIXED 2026-09-27 (still reported "on the side" after the first
    // cursor-tracking fix): this used to clamp x/y against `root.width`/
    // `root.height` -- but `root` is the whole pill, sized to just the
    // COMPACT display (`width: implicitWidth`, a line of icon+text tens of
    // px wide), not the expanded panel (`expandPanel`, its own much wider
    // child with its own `width: expandWidth`). Clamping into root's tiny
    // nominal size forced the tooltip back near root's origin regardless
    // of where the legend row (deep inside expandPanel) or the cursor
    // actually were. `hoverTip` right below never had this bug -- its own
    // comment already says "no left-flip and no right-edge clamp", which
    // this now matches.
    Rectangle {
        id: legendTip
        parent: root
        visible: root._legendHoverDesc.length > 0
        z: 100
        width: Math.min(240, legendTipText.implicitWidth + 16)
        height: legendTipText.implicitHeight + 12
        x: root._legendHoverPos.x - width / 2
        y: root._legendHoverPos.y - height - 10
        color: Qt.alpha(Theme.bg, 0.86)
        border.color: Theme.border
        border.width: 1
        radius: Theme.rounding

        Text {
            id: legendTipText
            anchors.fill: parent
            anchors.margins: 6
            text: root._legendHoverDesc
            wrapMode: Text.WordWrap
            color: Theme.text
            font.family: Theme.fontFamily
            font.pixelSize: Theme.fontSize - 3
        }
    }

    // Graph-hover tooltip -- the top processes at the graph point under the
    // cursor (see `hoverSnap`, driven by Graph.qml's hoveredIndex). A child
    // of `root` rather than `expandPanel` so it isn't clipped by the
    // panel's `clip: true` -- it sits right of the cursor in the graph's
    // right half and left of it in the left half, spilling out over the
    // desktop beside the panel.
    Rectangle {
        id: hoverTip
        parent: root
        visible: root.hoverTipActive && !!root.hoverSnap
                 && (root.hoverSnap.procs ? root.hoverSnap.procs.length : 0) > 0
        z: 100
        // Grow to fit the longest process line (full command, no elision);
        // 250 floor, 1100 cap so a pathological cmdline can't span the screen.
        width: Math.min(1100, Math.max(250, hoverTipCol.implicitWidth + 16))
        height: hoverTipCol.implicitHeight + 16
        // Vertically centred on the cursor (Graph coords mapped into this
        // pill's). No edge clamp -- overflowing the panel onto the background is
        // intended; only the top is floored so it never rides up over the
        // bar strip.
        // On the RIGHT of the cursor while it is in the right half of the
        // graph, on the LEFT of it while in the left half.
        x: graph.hoveredPixelX > graph.width / 2
           ? root._hoverCursorInPill.x + 16
           : root._hoverCursorInPill.x - 16 - width
        y: Math.max(root.height + 4, root._hoverCursorInPill.y - height / 2)
        color: Qt.alpha(Theme.bg, 0.86)
        border.color: Theme.border
        border.width: 1
        radius: Theme.rounding

        Column {
            id: hoverTipCol
            x: 8
            y: 8
            width: parent.width - 16
            spacing: 3

            Text {
                width: parent.width
                text: root.hoverSnap
                      ? (root._fmtAgo(root.hoverSnap.secs_ago) + "  ·  peak " + root._hoverValueFmt(root.hoverSnap.value))
                      : ""
                color: Theme.textDim
                font.family: Theme.fontFamily
                font.pixelSize: Theme.fontSize - 3
                font.italic: true
            }

            Repeater {
                model: root.hoverSnap ? (root.hoverSnap.procs ?? []) : []

                RowLayout {
                    required property var modelData
                    width: hoverTipCol.width
                    spacing: 6

                    Text {
                        text: modelData.detail ? modelData.name + " " + modelData.detail : modelData.name
                        color: Theme.text
                        font.family: Theme.fontFamily
                        font.pixelSize: Theme.fontSize - 3
                        elide: Text.ElideRight
                        Layout.fillWidth: true
                    }
                    Text {
                        text: root.procHistValueFmt(modelData.value)
                        color: Theme.textDim
                        font.family: Theme.fontFamily
                        font.pixelSize: Theme.fontSize - 3
                        horizontalAlignment: Text.AlignRight
                        Layout.preferredWidth: 64
                    }
                }
            }
        }
    }

    // Little name chip for the graph line directly under the cursor -- only
    // shows when a line is actually hovered (Graph bolds it + its legend
    // row already; this puts the name at the cursor too). Sits just above
    // the process tooltip, same left edge.
    Rectangle {
        id: lineChip
        parent: root
        visible: root.expanded && graph.hoveredLegendName.length > 0
        z: 101
        width: chipRow.implicitWidth + 16
        height: chipRow.implicitHeight + 8
        x: hoverTip.x
        y: hoverTip.y - height - 4
        color: Qt.alpha(Theme.bg, 0.86)
        border.color: Theme.border
        border.width: 1
        radius: Theme.rounding

        Row {
            id: chipRow
            anchors.centerIn: parent
            spacing: 6

            Rectangle {
                width: 8
                height: 8
                radius: 2
                anchors.verticalCenter: parent.verticalCenter
                color: root._hoveredLineColor
            }
            Text {
                text: graph.hoveredLegendName
                color: Theme.text
                font.family: Theme.fontFamily
                font.pixelSize: Theme.fontSize - 2
            }
        }
    }
}
