import QtQuick
import Quickshell
import Quickshell.Wayland
import "../theme"
import "../services"

// Notification popup stack. One instance per monitor (shell.qml's Variants),
// each always mapped -- the same "persistent transparent surface, input
// masked to just the live content" approach the bar uses, rather than the
// on-demand mapping the volume OSD does (which only reliably maps on one
// output here). Which monitors actually draw cards, and which notifications
// each gets, is decided centrally by NotifSvc (focused monitor first, then
// monitors.json's overflow list, then timed rotation if even that overflows)
// -- this file just renders whatever slice NotifSvc.cardsFor() hands it.
PanelWindow {
    id: root

    // `screen` is PanelWindow's own property -- set from shell.qml's
    // Variants. (Redeclaring it here shadows the real one and the surface
    // never lands on the right output -- that's the volume OSD's bug.)

    readonly property bool isTarget: NotifSvc.orderedMonitors.indexOf(root.screen.name) >= 0
    readonly property var cards: root.isTarget ? NotifSvc.cardsFor(root.screen.name) : []

    // Top-right box, not full-screen -- a full-screen Overlay surface with
    // ExclusionMode.Ignore doesn't reliably map on every output here (same
    // symptom the volume OSD hit); a partially-anchored sized surface, like
    // the bar, does.
    anchors {
        top: true
        right: true
    }
    // ExclusionMode.Ignore below means this surface doesn't respect the
    // bar's exclusive zone on its own -- without an explicit top margin the
    // surface's top edge sits at the real screen edge (y=0), under the bar,
    // not below it. Shrinking implicitHeight alone (below) only trims the
    // bottom edge; it was never enough on its own, it just went unnoticed
    // on bigger/higher-res screens where the overlap was a thin sliver.
    margins {
        top: Theme.barHeight
    }
    implicitWidth: 400
    implicitHeight: root.screen.height - Theme.barHeight
    color: "transparent"

    WlrLayershell.layer: WlrLayer.Overlay
    WlrLayershell.keyboardFocus: WlrKeyboardFocus.None
    WlrLayershell.exclusionMode: ExclusionMode.Ignore
    // Lets windowrules.lua target the cards for blur (opt-in per namespace
    // for layer-shell surfaces).
    WlrLayershell.namespace: "quickshell-notifications"

    // Only the card column's rectangle accepts input; everything else is
    // click-through. Explicit rect rather than `item:` -- the item form
    // walks the window tree and crashed on reload teardown.
    mask: Region {
        x: stack.x
        y: stack.y
        width: root.cards.length > 0 ? stack.width : 0
        height: root.cards.length > 0 ? stack.height : 0
        Region {
            x: contCard.x
            y: contCard.y
            width: contCard.visible ? contCard.width : 0
            height: contCard.visible ? contCard.height : 0
        }
    }

    // root.cards is a fresh JS array every time NotifSvc.pages recomputes --
    // including on a hover-only change (hover-start/-end just edit one
    // notification's expiry and rewrite state.json). Binding the Repeater
    // straight to that array made it treat every recompute as a brand-new
    // model and tear down + recreate *all* cards, replaying each one's
    // fade-in on any single card's hover. stackModel is kept in sync by id
    // (insert/move/set, mirroring NotifSvc._sync()) so a hover elsewhere
    // only updates that one row's data instead of rebuilding every delegate.
    ListModel {
        id: stackModel
        dynamicRoles: true
    }

    function _syncStack() {
        const wanted = root.cards;
        const wantedIds = wanted.map(n => n.id);

        for (let i = stackModel.count - 1; i >= 0; i--) {
            if (wantedIds.indexOf(stackModel.get(i).n.id) < 0)
                stackModel.remove(i);
        }
        for (let j = 0; j < wanted.length; j++) {
            const n = wanted[j];
            let at = -1;
            for (let k = 0; k < stackModel.count; k++) {
                if (stackModel.get(k).n.id === n.id) { at = k; break; }
            }
            if (at < 0) {
                stackModel.insert(j, { n: n });
            } else {
                if (at !== j)
                    stackModel.move(at, j, 1);
                if (JSON.stringify(stackModel.get(j).n) !== JSON.stringify(n))
                    stackModel.set(j, { n: n });
            }
        }
    }
    onCardsChanged: root._syncStack()
    Component.onCompleted: root._syncStack()

    // Two offsets stacked, both in the literal AutoCAD sense (curve
    // offset by a distance d moves a straight edge by d and changes an
    // arc's radius by d):
    //  1. HyprDecoration.outerRadius is a window's own corner curve
    //     offset OUTWARD from the bare `rounding` config value by the
    //     border thickness (Hyprland draws the border outside the content
    //     rect -- see that property's own comment).
    //  2. The card sits a further `HyprGaps.extraInset` INWARD from where
    //     a window's edge would be (see topMargin/rightMargin below), so
    //     its corner is that same curve offset inward by extraInset,
    //     which shrinks the radius by that same amount.
    // Skipping either term made the corner numerically-adjacent but
    // visually wrong: outerRadius alone (no step 2) looked bigger than a
    // window's despite the card sitting further inside the corner; bare
    // `rounding` minus extraInset (no step 1) undershot the border term
    // and came out too tight. `extraInset` itself moved to HyprGaps.qml
    // (was a local property here) once the clipboard/notification pickers
    // also wanted to sit the same amount further in than a bare window
    // edge (2026-09-28) -- see that singleton for why.
    readonly property real cardRadius: Math.max(0, HyprDecoration.outerRadius - HyprGaps.extraInset)

    Column {
        id: stack
        anchors.top: parent.top
        anchors.right: parent.right
        anchors.topMargin: HyprGaps.top + HyprGaps.extraInset
        anchors.rightMargin: HyprGaps.right + HyprGaps.extraInset
        spacing: 8
        visible: root.cards.length > 0

        Repeater {
            // Newest-first; the newest card sits at the top, closest to the
            // screen edge, same as notifyd's old reflow(). Which ids land
            // here (and on which monitor) comes from NotifSvc.cardsFor(),
            // synced into stackModel above.
            model: stackModel

            NotifCard {
                required property var model
                notification: model.n
                cardWidth: 360
                cornerRadius: root.cardRadius
                // Room from this card's top to the screen's bottom gap.
                availableHeight: root.height - stack.anchors.topMargin - y - stack.anchors.topMargin
                sliceIndex: 0
                sliceCount: Math.max(1, NotifSvc.liveColumns.length)
            }
        }
    }

    // Continuation column of dictation's live transcript on a non-host,
    // non-embedded monitor: same card, showing the next screen-high slice.
    readonly property int liveCol: NotifSvc.liveColumns.indexOf(root.screen.name)
    NotifCard {
        id: contCard
        visible: root.liveCol >= 1 && NotifSvc.liveNotification !== null && columnNeeded
        notification: NotifSvc.liveNotification ?? ({})
        cardWidth: 360
        cornerRadius: root.cardRadius
        x: root.width - width - stack.anchors.rightMargin
        y: stack.anchors.topMargin
        availableHeight: root.height - 2 * stack.anchors.topMargin
        sliceIndex: Math.max(1, root.liveCol)
        sliceCount: Math.max(1, NotifSvc.liveColumns.length)
    }

    // Off-canvas (x is past the 400px-wide surface, so nothing here is ever
    // actually composited): one real NotifCard per current notification,
    // just to get its true wrapped-text implicitHeight and hand that to
    // NotifSvc. Every monitor does this redundantly for every notification
    // -- harmless, since height only depends on content/width, not screen --
    // so the paging math in NotifSvc always has real numbers instead of a
    // guess at how WordWrap will break lines.
    Column {
        x: -10000
        width: 360

        Repeater {
            model: NotifSvc.popupModel

            NotifCard {
                required property var model
                notification: model.n
                cardWidth: 360
                // Measured as if alone at the top of the stack.
                availableHeight: root.height - 2 * stack.anchors.topMargin
                onImplicitHeightChanged: NotifSvc.reportHeight(model.n.id, implicitHeight)
                Component.onCompleted: NotifSvc.reportHeight(model.n.id, implicitHeight)
            }
        }
    }
}
