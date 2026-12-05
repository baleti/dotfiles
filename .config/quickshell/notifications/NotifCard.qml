import QtQuick
import Quickshell
import "../theme"
import "../services"
// One notification card. notifyd (headless) owns the lifetime -- this just
// draws whatever's in NotifSvc.popups and forwards clicks. Visuals port the
// old notifyd.toml: 2px frame in the cyan accent (red for critical),
// translucent dark card, 10px rounding, JetBrains Mono, 32px icon on the
// left, bold summary above the body, action buttons along the bottom.
//
// Mouse (matches the old dunstrc bindings): left = default action, or --
// when there is no default action -- summon the window that sent the
// notification (see NotifSvc.summonSource); middle = dismiss this card,
// right = dismiss all. A left-click drops the card either way. None of
// these destroy the notification -- notifyd keeps it invokable from
// history. The pointing-hand cursor over the card advertises all this.
Rectangle {
    id: root

    required property var notification
    property real cardWidth: 360
    property real cornerRadius: Theme.rounding
    // Height this card may grow to (the stack sets it to the room left
    // below the card's top). Only a body replaced in place -- dictation's
    // live transcript -- uses it: that one grows to fill the screen,
    // every other body stays capped at 260px.
    property real availableHeight: 0
    // Dictation's live transcript always grows, even before its first update lands.
    // Column of the live transcript this card renders (0 = the host card),
    // out of sliceCount. With sliceCount > 1 the body is cut into screen-high
    // slices, one per monitor; the last column follows the newest text.
    property int sliceIndex: 0
    property int sliceCount: 1
    readonly property bool sliced: live
    readonly property bool columnNeeded: sliceIndex === 0
        || bodyText.implicitHeight > root.liveBase + sliceIndex * Math.max(260, availableHeight - 80)
    // Shared scroll position of the live transcript (see NotifSvc): every
    // column derives its slice from it, so they scroll in tandem.
    readonly property real liveMaxBase: Math.max(0, bodyText.implicitHeight - sliceCount * bodyFlick.cap)
    readonly property real liveBase: NotifSvc.liveFollow ? liveMaxBase : Math.min(NotifSvc.liveBase, liveMaxBase)
    function liveScrollTo(v) {
        const b = Math.max(0, Math.min(liveMaxBase, v));
        NotifSvc.liveBase = b;
        NotifSvc.liveFollow = b >= liveMaxBase - 4;
    }
    readonly property bool live: (notification.app_name ?? "") === "Dictate"

    readonly property int urgency: notification.urgency ?? 1
    readonly property bool critical: urgency === 2
    readonly property bool low: urgency === 0
    readonly property bool isRss: (notification.app_name ?? "") === "rssd"
    readonly property string defaultAction: notification.default_action ?? ""
    // Buttons for every action except the invisible "default" one.
    readonly property var buttonActions:
        (notification.actions ?? []).filter(a => a.key !== "default")

    // Countdown bar: notifyd includes these only when the notification has a
    // real timeout (see render.rs's `expiry` map) -- persistent ones (no
    // auto-dismiss) get no bar rather than one stuck at some fixed position.
    readonly property var expiresAtMs: notification.expires_at_ms ?? null
    readonly property var timeoutMs: notification.timeout_ms ?? null
    readonly property bool hasCountdown:
        root.expiresAtMs !== null && root.timeoutMs !== null && root.timeoutMs > 0
    // Recomputed from the absolute expiry each tick (not animated down from
    // 1 on creation) so it stays correct even if this delegate gets torn
    // down and rebuilt mid-countdown -- the Repeater's array model does that
    // on any unrelated notification change.
    property real remainingFraction: 1
    // Set only while the pointer is actually over the card -- lets
    // onDestruction below release notifyd's hover-hold if this delegate gets
    // torn down mid-hover (Repeater rebuilds on unrelated model changes;
    // Exited never fires for a destroyed item).
    property bool hovering: false

    Timer {
        interval: 100
        running: root.hasCountdown
        repeat: true
        triggeredOnStart: true
        onTriggered: {
            const remaining = root.expiresAtMs - Date.now();
            root.remainingFraction = Math.max(0, Math.min(1, remaining / root.timeoutMs));
        }
    }

    width: cardWidth
    clip: true
    implicitHeight: {
        let bottom = bodyFlick.y + (bodyFlick.visible ? bodyFlick.height : 0);
        if (leadImage.visible)
            bottom = leadImage.y + leadImage.height;
        if (buttons.visible)
            bottom = buttons.y + buttons.height;
        return Math.max(bottom + 12, icon.y + icon.height + 12);
    }
    radius: root.cornerRadius
    color: root.critical ? Qt.rgba(0.11, 0.06, 0.06, 0.94) : Theme.bgAlpha
    // Matches AppLauncher.qml's card border (the mod-key-alone launcher
    // popup) -- was 2, visibly thicker than every other popup card here.
    border.width: 1
    border.color: root.critical ? Theme.red : (root.low ? Theme.muted : Theme.cyan)

    // notifyd already resolved the icon to a themed name, an absolute path,
    // or a PNG it wrote from an image-data hint. Turn a bare path into a
    // file:// url; look a themed name up in the icon theme.
    readonly property string iconSource: {
        const ic = (root.notification.icon ?? "").toString();
        if (ic.length === 0)
            return Quickshell.iconPath(root.critical ? "dialog-warning" : "dialog-information", "");
        if (ic.startsWith("file://"))
            return ic;
        if (ic.startsWith("/"))
            return "file://" + ic;
        return Quickshell.iconPath(ic, root.critical ? "dialog-warning" : "dialog-information");
    }

    // The card's "large image" (article art). notifyd keeps it separate from
    // `icon`; skip it when it's the same file the icon already shows.
    readonly property string imageSource: {
        const im = (root.notification.image ?? "").toString();
        if (im.length === 0 || im === (root.notification.icon ?? "").toString())
            return "";
        if (im.startsWith("file://"))
            return im;
        if (im.startsWith("/"))
            return "file://" + im;
        return "";
    }

    Image {
        id: icon
        x: 12
        y: 12
        width: 32
        height: 32
        fillMode: Image.PreserveAspectFit
        smooth: true
        asynchronous: true
        visible: status === Image.Ready
        source: root.iconSource
        sourceSize.width: 64
        sourceSize.height: 64

        // rssd cards: source favicon (this Image) + a small RSS badge, so a
        // glance says "feed item from <source>" before you read the text.
        Rectangle {
            visible: root.isRss
            width: 16
            height: 16
            radius: 8
            color: root.critical ? Qt.rgba(0.11, 0.06, 0.06, 1) : Theme.bg
            anchors.right: parent.right
            anchors.bottom: parent.bottom
            anchors.rightMargin: -4
            anchors.bottomMargin: -4

            Text {
                anchors.centerIn: parent
                text: Icons.rss
                font.family: Theme.iconFontFamily
                font.pixelSize: 10
                color: Theme.orange
            }
        }
    }

    Text {
        id: summary
        x: icon.visible ? 56 : 12
        y: 12
        width: root.width - x - 12
        text: root.notification.summary ?? ""
        textFormat: Text.PlainText
        elide: Text.ElideRight
        maximumLineCount: 2
        wrapMode: Text.WordWrap
        font.family: Theme.fontFamily
        font.pixelSize: Theme.fontSize
        font.bold: true
        color: root.critical ? "#ffffff" : (root.low ? Theme.textDim : Theme.text)
    }

    Flickable {
        id: bodyFlick
        x: summary.x
        y: summary.y + summary.height + (bodyText.text.length > 0 ? 4 : 0)
        width: summary.width
        // Room for the body when it may fill the card's available height:
        // everything except what sits above it and the bottom padding (and
        // the action buttons, if any).
        readonly property real fillCap: root.availableHeight - y - 12
            - (buttons.visible ? buttons.height + 8 : 0)
        readonly property real cap: (bodyText.updated || root.live) && root.availableHeight > 0
            ? Math.max(260, fillCap) : 260
        height: root.sliced
            ? Math.max(0, Math.min(cap, bodyText.implicitHeight - root.liveBase - root.sliceIndex * cap))
            : Math.min(bodyText.implicitHeight, cap)
        visible: bodyText.text.length > 0
        contentHeight: bodyText.implicitHeight
        clip: true
        interactive: !root.sliced && contentHeight > height
        Binding {
            target: bodyFlick
            property: "contentY"
            when: root.sliced
            value: root.liveBase + root.sliceIndex * bodyFlick.cap
        }
        property bool follow: true
        onContentYChanged: if (!root.sliced)
            follow = contentY >= contentHeight - height - 4
        // Wheel over any column of the live transcript scrolls them all.
        WheelHandler {
            enabled: root.sliced
            acceptedDevices: PointerDevice.Mouse | PointerDevice.TouchPad
            onWheel: event => root.liveScrollTo(root.liveBase - event.angleDelta.y / 2)
        }
        boundsBehavior: Flickable.StopAtBounds

        Text {
            id: bodyText
            width: bodyFlick.width
            text: root.notification.body ?? ""
            textFormat: Text.StyledText
            wrapMode: Text.WordWrap
            font.family: Theme.fontFamily
            font.pixelSize: Theme.fontSize - 1
            color: root.critical ? "#f5f5f5" : (root.low ? Theme.muted : Theme.textDim)
            onLinkActivated: link => Qt.openUrlExternally(link)

            // A body replaced in place (same id, e.g. dictation's live
            // transcript) grows to the card's availableHeight and follows its
            // newest text once it outgrows even that; a body that never
            // changes keeps the 260px cap and shows its start.
            property bool updated: false
            property string lastText: ""
            onTextChanged: () => {
                if (lastText !== "" && bodyText.text !== lastText) updated = true;
                lastText = bodyText.text;
            }
            onImplicitHeightChanged: {
                if (updated && !root.sliced && bodyFlick.follow) Qt.callLater(() => {
                    bodyFlick.contentY = Math.max(0, bodyFlick.contentHeight - bodyFlick.height);
                });
            }
        }
    }

    // Hover scrollbar for the live transcript: one handle spanning the whole
    // text, identical on every column, draggable.
    HoverHandler { id: cardHover }
    Rectangle {
        id: liveBar
        readonly property real total: Math.max(1, bodyText.implicitHeight)
        readonly property real view: root.sliceCount * bodyFlick.cap
        visible: root.live && (cardHover.hovered || barDrag.pressed) && total > view
        x: root.width - 9
        y: bodyFlick.y
        width: 5
        height: bodyFlick.height
        radius: 2.5
        color: "#22ffffff"
        Rectangle {
            width: parent.width
            radius: 2.5
            color: barDrag.pressed ? Theme.text : Theme.textDim
            y: root.liveBase / liveBar.total * liveBar.height
            height: Math.max(20, Math.min(1, liveBar.view / liveBar.total) * liveBar.height)
        }
        MouseArea {
            id: barDrag
            anchors.fill: parent
            anchors.leftMargin: -6
            function go(my) { root.liveScrollTo(my / liveBar.height * liveBar.total - liveBar.view / 2); }
            onPressed: mouse => go(mouse.y)
            onPositionChanged: mouse => { if (pressed) go(mouse.y); }
        }
    }

    // Article lead image (rssd, and any app that sends an image hint).
    Rectangle {
        id: leadImage
        x: summary.x
        y: bodyFlick.y + (bodyFlick.visible ? bodyFlick.height : 0)
                       + (root.imageSource !== "" ? 8 : 0)
        width: summary.width
        height: visible ? 132 : 0
        radius: Theme.rounding - 4
        clip: true
        color: "transparent"
        visible: root.imageSource !== "" && img.status === Image.Ready

        Image {
            id: img
            anchors.fill: parent
            source: root.imageSource
            fillMode: Image.PreserveAspectCrop
            asynchronous: true
            smooth: true
            sourceSize.width: 640
        }
    }

    // Action buttons.
    Row {
        id: buttons
        x: summary.x
        y: {
            if (leadImage.visible)
                return leadImage.y + leadImage.height + 8;
            if (bodyFlick.visible)
                return bodyFlick.y + bodyFlick.height + 8;
            return bodyFlick.y;
        }
        width: summary.width
        spacing: 6
        visible: root.buttonActions.length > 0

        Repeater {
            model: root.buttonActions

            Rectangle {
                id: btn
                required property var modelData
                height: 24
                width: Math.min(label.implicitWidth + 18, root.width - summary.x - 12)
                radius: Theme.rounding - 4
                color: btnArea.containsMouse ? Theme.cyan : "transparent"
                border.color: btnArea.containsMouse ? Theme.cyan : Theme.border
                border.width: 1

                Text {
                    id: label
                    anchors.centerIn: parent
                    text: btn.modelData.label
                    elide: Text.ElideRight
                    width: parent.width - 14
                    horizontalAlignment: Text.AlignHCenter
                    font.family: Theme.fontFamily
                    font.pixelSize: Theme.fontSize - 2
                    color: btnArea.containsMouse ? Theme.bg : Theme.text
                }

                MouseArea {
                    id: btnArea
                    anchors.fill: parent
                    hoverEnabled: true
                    cursorShape: Qt.PointingHandCursor
                    onClicked: {
                        NotifSvc.invokeKey(root.notification.id, btn.modelData.key);
                        NotifSvc.dismiss(root.notification.id);
                    }
                }
            }
        }
    }

    MouseArea {
        anchors.fill: parent
        acceptedButtons: Qt.LeftButton | Qt.MiddleButton | Qt.RightButton
        propagateComposedEvents: true
        hoverEnabled: true
        // The whole card is a click target -- say so. (Action buttons and
        // body links set their own cursor; they sit above this.)
        cursorShape: Qt.PointingHandCursor
        // Sit behind the buttons / body links.
        z: -1
        // Hold notifyd's countdown while the pointer is over the card, and
        // restart it at full duration on leave -- a reset, not a resume, so
        // reading a notification never lets it expire mid-glance.
        onEntered: { root.hovering = true; NotifSvc.hoverStart(root.notification.id); }
        onExited: { root.hovering = false; NotifSvc.hoverEnd(root.notification.id); }
        onClicked: mouse => {
            if (mouse.button === Qt.LeftButton) {
                if (root.defaultAction.length > 0)
                    NotifSvc.invokeDefault(root.notification.id);
                else
                    NotifSvc.summonSource(root.notification);
                NotifSvc.dismiss(root.notification.id);
            } else if (mouse.button === Qt.MiddleButton) {
                NotifSvc.dismiss(root.notification.id);
            } else if (mouse.button === Qt.RightButton) {
                NotifSvc.closeAll();
            }
        }
    }

    opacity: 0
    Component.onCompleted: opacity = 1
    Component.onDestruction: {
        if (root.hovering)
            NotifSvc.hoverEnd(root.notification.id);
    }
    Behavior on opacity { NumberAnimation { duration: 120 } }
}
