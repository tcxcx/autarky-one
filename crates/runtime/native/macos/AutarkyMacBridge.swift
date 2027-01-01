import AppKit
import ApplicationServices
import Carbon
import CoreFoundation
import CoreGraphics
import Foundation
import ImageIO
import ScreenCaptureKit
import UniformTypeIdentifiers

private let magicTag: Int64 = 0x4155_5441_524B_5931
private let opaqueBlackColor: CGColor = CGColor(red: 0, green: 0, blue: 0, alpha: 1)

public typealias CaptureCallback = @convention(c) (
    UnsafeMutableRawPointer?,
    UnsafePointer<UInt8>?,
    Int,
    Int32
) -> Void

public typealias TakeoverCallback = @convention(c) (UnsafeMutableRawPointer?) -> Void

private struct RectDTO: Codable {
    let x: Double
    let y: Double
    let width: Double
    let height: Double
}

private struct PointDTO: Codable {
    let x: Double
    let y: Double
}

private struct PermissionsDTO: Codable {
    let screenCapture: Bool
    let accessibility: Bool
    let postEvent: Bool
    let listenEvent: Bool
    let secureEventInput: Bool
}

private struct DisplayDTO: Codable {
    let displayId: UInt32
    let name: String
    let isPrimary: Bool
    let bounds: RectDTO
    let pixelWidth: UInt32
    let pixelHeight: UInt32
    let scaleFactor: Double
    let refreshHz: UInt16?
}

private struct WindowDTO: Codable {
    let windowId: UInt64
    let ownerName: String
    let bundleId: String?
    let title: String
    let layer: Int32
    let alpha: Float
    let bounds: RectDTO
    let isFrontmost: Bool
    let privateBrowsing: Bool
}

private struct FocusedElementDTO: Codable {
    let appName: String
    let bundleId: String?
    let windowTitle: String
    let role: String?
    let editability: String
    let valuePreview: String?
    let secureInputEnabled: Bool
    let elementBounds: RectDTO?
    let privateBrowsing: Bool
}

private struct KeyboardLayoutDTO: Codable {
    let inputSourceId: String?
}

private struct OverlayItemDTO: Decodable {
    let kind: String
    let label: String?
    let haltShortcut: String?
    let paused: Bool?
    let anchor: PointDTO?
    let text: String?
    let rect: RectDTO?
    let points: [PointDTO]?
    let strokeWidth: Float?
}

private struct OverlayCommandDTO: Decodable {
    let op: String
    let displayId: UInt32?
    let id: String?
    let item: OverlayItemDTO?
}

private final class BridgeState: @unchecked Sendable {
    let lock = NSLock()
    let sckQueue = DispatchQueue(label: "autarky.macos.sck")
    var cachedContent: SCShareableContent?
    var reconfigRegistered = false
    var appInitialized = false
    var displayConfigGen: UInt64 = 0
    var overlayWindowIds = Set<CGWindowID>()
    var overlayPanels: [String: NSPanel] = [:]
    var overlayItems: [String: OverlayItemDTO] = [:]
    var overlayDisplayMap: [String: UInt32] = [:]

    static let shared = BridgeState()

    func ensureReconfigCallback() {
        lock.lock()
        let need = !reconfigRegistered
        if need {
            reconfigRegistered = true
        }
        lock.unlock()
        if need {
            CGDisplayRegisterReconfigurationCallback(displayReconfigCallback, nil)
        }
    }

    func bumpDisplayConfigGen() {
        lock.lock()
        displayConfigGen &+= 1
        lock.unlock()
        invalidateContentCache()
    }

    func currentDisplayConfigGen() -> UInt64 {
        ensureReconfigCallback()
        lock.lock()
        defer { lock.unlock() }
        return displayConfigGen
    }

    func invalidateContentCache() {
        sckQueue.async {
            self.cachedContent = nil
        }
    }

    func withShareableContent(completion: @escaping (SCShareableContent?, Error?) -> Void) {
        ensureReconfigCallback()
        sckQueue.async {
            if let existing = self.cachedContent {
                completion(existing, nil)
                return
            }
            SCShareableContent.getExcludingDesktopWindows(false, onScreenWindowsOnly: true) { content, error in
                self.sckQueue.async {
                    if let content = content {
                        self.cachedContent = content
                    }
                    completion(content, error)
                }
            }
        }
    }

    func excludedWindowIds() -> Set<CGWindowID> {
        lock.lock()
        defer { lock.unlock() }
        return overlayWindowIds
    }

    func recordOverlayWindowId(_ wid: CGWindowID) {
        guard wid != 0 else { return }
        lock.lock()
        overlayWindowIds.insert(wid)
        lock.unlock()
        invalidateContentCache()
    }

    func removeOverlayWindowId(_ wid: CGWindowID) {
        guard wid != 0 else { return }
        lock.lock()
        overlayWindowIds.remove(wid)
        lock.unlock()
        invalidateContentCache()
    }
}

private func displayReconfigCallback(
    display: CGDirectDisplayID,
    flags: CGDisplayChangeSummaryFlags,
    userInfo: UnsafeMutableRawPointer?
) {
    if !flags.contains(.beginConfigurationFlag) {
        BridgeState.shared.bumpDisplayConfigGen()
    } else {
        BridgeState.shared.invalidateContentCache()
    }
}

private final class SingleFireCaptureCallback: @unchecked Sendable {
    private let lock = NSLock()
    private var fired = false
    private let ctx: UnsafeMutableRawPointer?
    private let callback: CaptureCallback

    init(ctx: UnsafeMutableRawPointer?, callback: @escaping CaptureCallback) {
        self.ctx = ctx
        self.callback = callback
    }

    func fire(bytes: Data?, errCode: Int32) {
        lock.lock()
        if fired {
            lock.unlock()
            return
        }
        fired = true
        lock.unlock()
        if let bytes = bytes, !bytes.isEmpty {
            bytes.withUnsafeBytes { raw in
                let ptr = raw.bindMemory(to: UInt8.self).baseAddress
                callback(ctx, ptr, raw.count, errCode)
            }
        } else {
            callback(ctx, nil, 0, errCode)
        }
    }

    deinit {
        fire(bytes: nil, errCode: 6)
    }
}

private func writeJSON<T: Encodable>(
    _ value: T,
    outPtr: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
    outLen: UnsafeMutablePointer<Int>
) -> Bool {
    guard let data = try? JSONEncoder().encode(value) else {
        outPtr.pointee = nil
        outLen.pointee = 0
        return false
    }
    let count = data.count
    let buf = UnsafeMutablePointer<UInt8>.allocate(capacity: max(1, count))
    if count > 0 {
        data.copyBytes(to: buf, count: count)
    }
    outPtr.pointee = buf
    outLen.pointee = count
    return true
}

private func isPrivateWindowTitle(_ title: String) -> Bool {
    let lower = title.lowercased()
    return lower.contains("private browsing")
        || lower.contains("private window")
        || lower.contains("inprivate")
        || lower.contains("incognito")
}

private func makeTaggedSource() -> CGEventSource? {
    let source = CGEventSource(stateID: .privateState)
    source?.userData = magicTag
    return source
}

private func encodeJPEG(_ image: CGImage, quality: Double) -> Data? {
    let data = NSMutableData()
    guard let dest = CGImageDestinationCreateWithData(data, UTType.jpeg.identifier as CFString, 1, nil) else {
        return nil
    }
    let opts: [CFString: Any] = [kCGImageDestinationLossyCompressionQuality: quality]
    CGImageDestinationAddImage(dest, image, opts as CFDictionary)
    guard CGImageDestinationFinalize(dest) else {
        return nil
    }
    return data as Data
}

private func paintBlackBoxes(_ image: CGImage, packedRects: [UInt32]) -> CGImage? {
    if packedRects.isEmpty {
        return image
    }
    let width = image.width
    let height = image.height
    let colorSpace = CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB()
    let bitmapInfo = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
    guard let ctx = CGContext(
        data: nil,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: width * 4,
        space: colorSpace,
        bitmapInfo: bitmapInfo
    ) else {
        return nil
    }
    ctx.draw(image, in: CGRect(x: 0, y: 0, width: width, height: height))
    ctx.setFillColor(CGColor(red: 0, green: 0, blue: 0, alpha: 1))
    var idx = 0
    while idx + 3 < packedRects.count {
        let rx = Double(packedRects[idx])
        let ry = Double(packedRects[idx + 1])
        let rw = Double(packedRects[idx + 2])
        let rh = Double(packedRects[idx + 3])
        let flipped = CGRect(
            x: rx,
            y: Double(height) - ry - rh,
            width: rw,
            height: rh
        )
        ctx.fill(flipped)
        idx += 4
    }
    return ctx.makeImage()
}

private final class AutarkyOverlayView: NSView {
    var item: OverlayItemDTO?
    var panelOriginCg: CGPoint = .zero

    override var isFlipped: Bool { true }

    override func draw(_ dirtyRect: NSRect) {
        super.draw(dirtyRect)
        NSColor.clear.setFill()
        bounds.fill()
        guard let item = item else { return }

        switch item.kind {
        case "control_indicator":
            let paused = item.paused ?? false
            let accent = paused
                ? NSColor(srgbRed: 0.96, green: 0.62, blue: 0.04, alpha: 0.95)
                : NSColor(srgbRed: 0.06, green: 0.72, blue: 0.51, alpha: 0.95)
            let pillRect = bounds.insetBy(dx: 4, dy: 4)
            let path = NSBezierPath(roundedRect: pillRect, xRadius: 14, yRadius: 14)
            NSColor(srgbRed: 0.07, green: 0.09, blue: 0.13, alpha: 0.88).setFill()
            path.fill()
            accent.setStroke()
            path.lineWidth = 2.0
            path.stroke()
            let title = item.label ?? (paused ? "Paused" : "Active")
            let shortcut = item.haltShortcut ?? "Cmd+Opt+Ctrl+Esc"
            let combined = "\(title)  [\(shortcut)]"
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 13, weight: .semibold),
                .foregroundColor: NSColor.white,
            ]
            (combined as NSString).draw(at: NSPoint(x: 16, y: 11), withAttributes: attrs)
        case "callout":
            let boxRect = bounds.insetBy(dx: 4, dy: 4)
            let path = NSBezierPath(roundedRect: boxRect, xRadius: 10, yRadius: 10)
            NSColor(srgbRed: 0.07, green: 0.09, blue: 0.13, alpha: 0.92).setFill()
            path.fill()
            NSColor(srgbRed: 0.22, green: 0.74, blue: 0.97, alpha: 0.95).setStroke()
            path.lineWidth = 2.0
            path.stroke()
            let attrs: [NSAttributedString.Key: Any] = [
                .font: NSFont.systemFont(ofSize: 13, weight: .medium),
                .foregroundColor: NSColor.white,
            ]
            ((item.text ?? "") as NSString).draw(in: boxRect.insetBy(dx: 10, dy: 8), withAttributes: attrs)
        case "highlight_box":
            let boxRect = bounds.insetBy(dx: 3, dy: 3)
            let path = NSBezierPath(roundedRect: boxRect, xRadius: 6, yRadius: 6)
            NSColor(srgbRed: 0.22, green: 0.74, blue: 0.97, alpha: 0.14).setFill()
            path.fill()
            NSColor(srgbRed: 0.22, green: 0.74, blue: 0.97, alpha: 0.95).setStroke()
            path.lineWidth = 3.0
            path.stroke()
            if let label = item.label, !label.isEmpty {
                let attrs: [NSAttributedString.Key: Any] = [
                    .font: NSFont.systemFont(ofSize: 12, weight: .semibold),
                    .foregroundColor: NSColor.white,
                ]
                (label as NSString).draw(at: NSPoint(x: 10, y: 6), withAttributes: attrs)
            }
        case "freehand_stroke":
            guard let pts = item.points, pts.count >= 2 else { return }
            let path = NSBezierPath()
            path.lineWidth = CGFloat(max(1.0, item.strokeWidth ?? 3.0))
            path.lineCapStyle = .round
            path.lineJoinStyle = .round
            for (i, pt) in pts.enumerated() {
                let local = NSPoint(x: pt.x - panelOriginCg.x, y: pt.y - panelOriginCg.y)
                if i == 0 {
                    path.move(to: local)
                } else {
                    path.line(to: local)
                }
            }
            NSColor(srgbRed: 0.98, green: 0.45, blue: 0.09, alpha: 0.92).setStroke()
            path.stroke()
        default:
            break
        }
    }
}

private func appKitFrame(for cgRect: CGRect, primaryHeight: Double) -> NSRect {
    return NSRect(
        x: cgRect.origin.x,
        y: primaryHeight - (cgRect.origin.y + cgRect.size.height),
        width: cgRect.size.width,
        height: cgRect.size.height
    )
}

private func panelGeometry(for item: OverlayItemDTO, displayId: UInt32) -> (CGRect, CGPoint) {
    let displayBounds = CGDisplayBounds(displayId)
    switch item.kind {
    case "control_indicator":
        let rect = CGRect(x: displayBounds.origin.x + 20, y: displayBounds.origin.y + 38, width: 320, height: 42)
        return (rect, rect.origin)
    case "callout":
        let ax = item.anchor?.x ?? displayBounds.origin.x + 40
        let ay = item.anchor?.y ?? displayBounds.origin.y + 80
        let rect = CGRect(x: ax, y: ay, width: 280, height: 64)
        return (rect, rect.origin)
    case "highlight_box":
        let r = item.rect ?? RectDTO(x: displayBounds.origin.x, y: displayBounds.origin.y, width: 100, height: 100)
        let rect = CGRect(x: r.x, y: r.y, width: max(12, r.width), height: max(12, r.height))
        return (rect, rect.origin)
    case "freehand_stroke":
        let pts = item.points ?? []
        guard let first = pts.first else {
            return (CGRect(x: displayBounds.origin.x, y: displayBounds.origin.y, width: 16, height: 16), displayBounds.origin)
        }
        var minX = first.x
        var maxX = first.x
        var minY = first.y
        var maxY = first.y
        for p in pts {
            minX = min(minX, p.x)
            maxX = max(maxX, p.x)
            minY = min(minY, p.y)
            maxY = max(maxY, p.y)
        }
        let pad = Double(max(6.0, (item.strokeWidth ?? 3.0) * 2.0))
        let rect = CGRect(x: minX - pad, y: minY - pad, width: max(16, (maxX - minX) + pad * 2), height: max(16, (maxY - minY) + pad * 2))
        return (rect, rect.origin)
    default:
        let rect = CGRect(x: displayBounds.origin.x, y: displayBounds.origin.y, width: 16, height: 16)
        return (rect, rect.origin)
    }
}

private func applyOverlayOnMain(_ cmd: OverlayCommandDTO) {
    let state = BridgeState.shared
    let primaryHeight = Double(CGDisplayBounds(CGMainDisplayID()).size.height)

    func closePanel(key: String) {
        if let panel = state.overlayPanels.removeValue(forKey: key) {
            let wid = CGWindowID(max(0, panel.windowNumber))
            panel.orderOut(nil)
            panel.close()
            state.removeOverlayWindowId(wid)
        }
        state.overlayItems.removeValue(forKey: key)
        state.overlayDisplayMap.removeValue(forKey: key)
    }

    switch cmd.op {
    case "upsert":
        guard let displayId = cmd.displayId, let id = cmd.id, let item = cmd.item else { return }
        let key = "\(displayId):\(id)"
        let (cgRect, originCg) = panelGeometry(for: item, displayId: displayId)
        let frame = appKitFrame(for: cgRect, primaryHeight: primaryHeight)

        let panel: NSPanel
        if let existing = state.overlayPanels[key] {
            panel = existing
            panel.setFrame(frame, display: true)
        } else {
            panel = NSPanel(
                contentRect: frame,
                styleMask: [.borderless, .nonactivatingPanel],
                backing: .buffered,
                defer: false
            )
            panel.ignoresMouseEvents = true
            panel.isOpaque = false
            panel.backgroundColor = .clear
            panel.hasShadow = false
            panel.level = .floating
            panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .ignoresCycle]
            panel.sharingType = .none
            panel.contentView = AutarkyOverlayView(frame: NSRect(origin: .zero, size: frame.size))
            state.overlayPanels[key] = panel
            state.overlayDisplayMap[key] = displayId
        }
        if let view = panel.contentView as? AutarkyOverlayView {
            view.frame = NSRect(origin: .zero, size: frame.size)
            view.item = item
            view.panelOriginCg = originCg
            view.needsDisplay = true
        }
        state.overlayItems[key] = item
        panel.orderFrontRegardless()
        state.recordOverlayWindowId(CGWindowID(max(0, panel.windowNumber)))
    case "clear":
        guard let displayId = cmd.displayId, let id = cmd.id else { return }
        closePanel(key: "\(displayId):\(id)")
    case "clear_display":
        guard let displayId = cmd.displayId else { return }
        let keys = state.overlayDisplayMap.filter { $0.value == displayId }.map { $0.key }
        for key in keys {
            closePanel(key: key)
        }
    case "clear_all":
        let keys = Array(state.overlayPanels.keys)
        for key in keys {
            closePanel(key: key)
        }
    default:
        break
    }
}

private func axString(_ element: AXUIElement, _ attr: CFString) -> String? {
    var value: CFTypeRef?
    let err = AXUIElementCopyAttributeValue(element, attr, &value)
    guard err == .success, let str = value as? String else { return nil }
    return str
}

private func asAXUIElement(_ ref: CFTypeRef?) -> AXUIElement? {
    guard let ref = ref, CFGetTypeID(ref) == AXUIElementGetTypeID() else {
        return nil
    }
    return unsafeBitCast(ref, to: AXUIElement.self)
}

private func asAXValue(_ ref: CFTypeRef?) -> AXValue? {
    guard let ref = ref, CFGetTypeID(ref) == AXValueGetTypeID() else {
        return nil
    }
    return unsafeBitCast(ref, to: AXValue.self)
}

private func axRect(_ element: AXUIElement) -> RectDTO? {
    var posVal: CFTypeRef?
    var sizeVal: CFTypeRef?
    guard AXUIElementCopyAttributeValue(element, kAXPositionAttribute as CFString, &posVal) == .success,
          AXUIElementCopyAttributeValue(element, kAXSizeAttribute as CFString, &sizeVal) == .success,
          let pv = asAXValue(posVal), let sv = asAXValue(sizeVal) else {
        return nil
    }
    var pt = CGPoint.zero
    var sz = CGSize.zero
    guard AXValueGetValue(pv, .cgPoint, &pt),
          AXValueGetValue(sv, .cgSize, &sz) else {
        return nil
    }
    return RectDTO(x: Double(pt.x), y: Double(pt.y), width: Double(sz.width), height: Double(sz.height))
}

private func axBool(_ element: AXUIElement, _ attr: CFString) -> Bool? {
    var value: CFTypeRef?
    let err = AXUIElementCopyAttributeValue(element, attr, &value)
    guard err == .success, let num = value as? NSNumber else { return nil }
    return num.boolValue
}

public typealias TapReadyCallback = @convention(c) (UnsafeMutableRawPointer?, Int32) -> Void

private final class EventTapHandle: @unchecked Sendable {
    let lock = NSLock()
    let ctx: UnsafeMutableRawPointer?
    let onTakeover: TakeoverCallback
    let onHotkey: TakeoverCallback
    var runLoop: CFRunLoop?
    var port: CFMachPort?
    var stopped = false

    init(
        ctx: UnsafeMutableRawPointer?,
        onTakeover: @escaping TakeoverCallback,
        onHotkey: @escaping TakeoverCallback
    ) {
        self.ctx = ctx
        self.onTakeover = onTakeover
        self.onHotkey = onHotkey
    }
}

private func eventTapCallback(
    proxy: CGEventTapProxy,
    type: CGEventType,
    event: CGEvent,
    userInfo: UnsafeMutableRawPointer?
) -> Unmanaged<CGEvent>? {
    guard let userInfo = userInfo else {
        return Unmanaged.passUnretained(event)
    }
    let handle = Unmanaged<EventTapHandle>.fromOpaque(userInfo).takeUnretainedValue()
    if type == .tapDisabledByTimeout || type == .tapDisabledByUserInput {
        handle.lock.lock()
        let port = handle.port
        handle.lock.unlock()
        if let port = port {
            CGEvent.tapEnable(tap: port, enable: true)
        }
        return Unmanaged.passUnretained(event)
    }
    if event.getIntegerValueField(.eventSourceUserData) == magicTag {
        return Unmanaged.passUnretained(event)
    }
    if type == .keyDown {
        let keyCode = event.getIntegerValueField(.keyboardEventKeycode)
        let flags = event.flags
        let required: CGEventFlags = [.maskCommand, .maskAlternate, .maskControl]
        if keyCode == 53 && flags.intersection(required) == required {
            handle.onHotkey(handle.ctx)
            return Unmanaged.passUnretained(event)
        }
    }
    handle.onTakeover(handle.ctx)
    return Unmanaged.passUnretained(event)
}

@_cdecl("autarky_macos_is_gui_session")
public func autarky_macos_is_gui_session() -> Bool {
    guard let dict = CGSessionCopyCurrentDictionary() as? [String: Any] else {
        return false
    }
    return (dict[kCGSessionOnConsoleKey as String] as? Bool) ?? false
}

@_cdecl("autarky_macos_app_init_accessory")
public func autarky_macos_app_init_accessory() {
    let app = NSApplication.shared
    app.setActivationPolicy(.accessory)
    BridgeState.shared.lock.lock()
    BridgeState.shared.appInitialized = true
    BridgeState.shared.lock.unlock()
    BridgeState.shared.ensureReconfigCallback()
}

@_cdecl("autarky_macos_display_config_gen")
public func autarky_macos_display_config_gen() -> UInt64 {
    return BridgeState.shared.currentDisplayConfigGen()
}

@_cdecl("autarky_macos_app_run")
public func autarky_macos_app_run() {
    NSApplication.shared.run()
}

@_cdecl("autarky_macos_app_stop")
public func autarky_macos_app_stop() {
    DispatchQueue.main.async {
        NSApp.stop(nil)
        if let ev = NSEvent.otherEvent(
            with: .applicationDefined,
            location: .zero,
            modifierFlags: [],
            timestamp: 0,
            windowNumber: 0,
            context: nil,
            subtype: 0,
            data1: 0,
            data2: 0
        ) {
            NSApp.postEvent(ev, atStart: true)
        }
    }
}

@_cdecl("autarky_macos_free_str")
public func autarky_macos_free_str(_ ptr: UnsafeMutablePointer<UInt8>?, _ len: Int) {
    ptr?.deallocate()
}

@_cdecl("autarky_macos_is_secure_event_input_enabled")
public func autarky_macos_is_secure_event_input_enabled() -> Bool {
    return IsSecureEventInputEnabled()
}

@_cdecl("autarky_macos_probe_permissions_json")
public func autarky_macos_probe_permissions_json(
    _ outPtr: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
    _ outLen: UnsafeMutablePointer<Int>
) -> Bool {
    let dto = PermissionsDTO(
        screenCapture: CGPreflightScreenCaptureAccess(),
        accessibility: AXIsProcessTrusted(),
        postEvent: CGPreflightPostEventAccess(),
        listenEvent: CGPreflightListenEventAccess(),
        secureEventInput: IsSecureEventInputEnabled()
    )
    return writeJSON(dto, outPtr: outPtr, outLen: outLen)
}

@_cdecl("autarky_macos_list_displays_json")
public func autarky_macos_list_displays_json(
    _ outPtr: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
    _ outLen: UnsafeMutablePointer<Int>
) -> Bool {
    BridgeState.shared.ensureReconfigCallback()
    var count: UInt32 = 0
    CGGetActiveDisplayList(0, nil, &count)
    var ids = [CGDirectDisplayID](repeating: 0, count: Int(count))
    CGGetActiveDisplayList(count, &ids, &count)
    let primaryId = CGMainDisplayID()
    var displays: [DisplayDTO] = []

    for id in ids {
        let bounds = CGDisplayBounds(id)
        var pixelW = UInt32(max(0, CGDisplayPixelsWide(id)))
        var pixelH = UInt32(max(0, CGDisplayPixelsHigh(id)))
        var refresh: UInt16? = nil
        if let mode = CGDisplayCopyDisplayMode(id) {
            pixelW = UInt32(max(0, mode.pixelWidth))
            pixelH = UInt32(max(0, mode.pixelHeight))
            if mode.refreshRate > 0.0 && mode.refreshRate.isFinite {
                refresh = UInt16(min(Double(UInt16.max), mode.refreshRate.rounded()))
            }
        }
        let scale = Double(pixelW) / max(1.0, Double(bounds.size.width))
        let name = CGDisplayIsBuiltin(id) != 0 ? "Built-in Display" : "Display \(id)"
        displays.append(DisplayDTO(
            displayId: id,
            name: name,
            isPrimary: id == primaryId,
            bounds: RectDTO(
                x: Double(bounds.origin.x),
                y: Double(bounds.origin.y),
                width: Double(bounds.size.width),
                height: Double(bounds.size.height)
            ),
            pixelWidth: pixelW,
            pixelHeight: pixelH,
            scaleFactor: scale,
            refreshHz: refresh
        ))
    }
    return writeJSON(displays, outPtr: outPtr, outLen: outLen)
}

@_cdecl("autarky_macos_visible_windows_json")
public func autarky_macos_visible_windows_json(
    _ outPtr: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
    _ outLen: UnsafeMutablePointer<Int>
) -> Bool {
    let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    guard let raw = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] else {
        return writeJSON([WindowDTO](), outPtr: outPtr, outLen: outLen)
    }
    let excluded = BridgeState.shared.excludedWindowIds()
    let frontPid = NSWorkspace.shared.frontmostApplication?.processIdentifier
    var appCache: [Int32: String?] = [:]
    var out: [WindowDTO] = []

    for info in raw {
        let wid = (info[kCGWindowNumber as String] as? UInt32) ?? 0
        if excluded.contains(wid) {
            continue
        }
        let layer = Int32((info[kCGWindowLayer as String] as? Int) ?? 0)
        let alpha = Float((info[kCGWindowAlpha as String] as? Double) ?? 1.0)
        if layer < 0 || alpha <= 0.0 {
            continue
        }
        let pid = (info[kCGWindowOwnerPID as String] as? Int32) ?? 0
        let ownerName = (info[kCGWindowOwnerName as String] as? String) ?? ""
        let title = (info[kCGWindowName as String] as? String) ?? ""
        var bounds = CGRect.zero
        if let dict = info[kCGWindowBounds as String] as? NSDictionary {
            CGRectMakeWithDictionaryRepresentation(dict, &bounds)
        }
        let bundleId: String?
        if let cached = appCache[pid] {
            bundleId = cached
        } else {
            let b = NSRunningApplication(processIdentifier: pid)?.bundleIdentifier
            appCache[pid] = b
            bundleId = b
        }
        out.append(WindowDTO(
            windowId: UInt64(wid),
            ownerName: ownerName,
            bundleId: bundleId,
            title: title,
            layer: layer,
            alpha: alpha,
            bounds: RectDTO(
                x: Double(bounds.origin.x),
                y: Double(bounds.origin.y),
                width: Double(bounds.size.width),
                height: Double(bounds.size.height)
            ),
            isFrontmost: frontPid != nil && pid == frontPid,
            privateBrowsing: isPrivateWindowTitle(title)
        ))
    }
    return writeJSON(out, outPtr: outPtr, outLen: outLen)
}

@_cdecl("autarky_macos_focused_element_json")
public func autarky_macos_focused_element_json(
    _ outPtr: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
    _ outLen: UnsafeMutablePointer<Int>
) -> Bool {
    let front = NSWorkspace.shared.frontmostApplication
    let appName = front?.localizedName ?? ""
    let bundleId = front?.bundleIdentifier
    let secureInput = IsSecureEventInputEnabled()
    var windowTitle = ""
    var role: String? = nil
    var editability = "unknown"
    var valuePreview: String? = nil
    var elemBounds: RectDTO? = nil

    if AXIsProcessTrusted(), let pid = front?.processIdentifier {
        let appEl = AXUIElementCreateApplication(pid)
        var winRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(appEl, kAXFocusedWindowAttribute as CFString, &winRef) == .success,
           let winEl = asAXUIElement(winRef) {
            windowTitle = axString(winEl, kAXTitleAttribute as CFString) ?? ""
        }
        var focRef: CFTypeRef?
        if AXUIElementCopyAttributeValue(appEl, kAXFocusedUIElementAttribute as CFString, &focRef) == .success,
           let focEl = asAXUIElement(focRef) {
            role = axString(focEl, kAXRoleAttribute as CFString)
            elemBounds = axRect(focEl)
            if let settable = axBool(focEl, "AXEditable" as CFString) {
                editability = settable ? "editable" : "non_editable"
            } else if let r = role {
                if r == "AXTextField" || r == "AXTextArea" || r == "AXComboBox" || r == "AXSearchField" {
                    editability = "editable"
                } else {
                    editability = "non_editable"
                }
            }
            if !secureInput && role != "AXSecureTextField" {
                if let rawVal = axString(focEl, kAXValueAttribute as CFString), !rawVal.isEmpty {
                    valuePreview = String(rawVal.prefix(256))
                }
            }
        }
    }

    let dto = FocusedElementDTO(
        appName: appName,
        bundleId: bundleId,
        windowTitle: windowTitle,
        role: role,
        editability: editability,
        valuePreview: valuePreview,
        secureInputEnabled: secureInput,
        elementBounds: elemBounds,
        privateBrowsing: isPrivateWindowTitle(windowTitle)
    )
    return writeJSON(dto, outPtr: outPtr, outLen: outLen)
}

@_cdecl("autarky_macos_cursor_pos")
public func autarky_macos_cursor_pos(
    _ outX: UnsafeMutablePointer<Double>,
    _ outY: UnsafeMutablePointer<Double>
) -> Bool {
    guard let ev = CGEvent(source: nil) else { return false }
    outX.pointee = Double(ev.location.x)
    outY.pointee = Double(ev.location.y)
    return true
}

@_cdecl("autarky_macos_keyboard_layout_json")
public func autarky_macos_keyboard_layout_json(
    _ outPtr: UnsafeMutablePointer<UnsafeMutablePointer<UInt8>?>,
    _ outLen: UnsafeMutablePointer<Int>
) -> Bool {
    var sourceId: String? = nil
    if let unmanaged = TISCopyCurrentKeyboardInputSource() {
        let source = unmanaged.takeRetainedValue()
        if let rawPtr = TISGetInputSourceProperty(source, kTISPropertyInputSourceID) {
            let cfStr = Unmanaged<CFString>.fromOpaque(rawPtr).takeUnretainedValue()
            sourceId = cfStr as String
        }
    }
    return writeJSON(KeyboardLayoutDTO(inputSourceId: sourceId), outPtr: outPtr, outLen: outLen)
}

@_cdecl("autarky_macos_capture_display")
public func autarky_macos_capture_display(
    _ displayId: UInt32,
    _ hasSourceRect: Bool,
    _ srcX: Double,
    _ srcY: Double,
    _ srcW: Double,
    _ srcH: Double,
    _ outW: Int32,
    _ outH: Int32,
    _ jpegQuality: Double,
    _ blackBoxesPtr: UnsafePointer<UInt32>?,
    _ blackBoxesCount: Int,
    _ ctx: UnsafeMutableRawPointer?,
    _ callback: CaptureCallback
) {
    let once = SingleFireCaptureCallback(ctx: ctx, callback: callback)
    if !CGPreflightScreenCaptureAccess() {
        once.fire(bytes: nil, errCode: 1)
        return
    }
    var packedRects: [UInt32] = []
    if let ptr = blackBoxesPtr, blackBoxesCount > 0 {
        let total = blackBoxesCount * 4
        packedRects = Array(UnsafeBufferPointer(start: ptr, count: total))
    }
    let sourceRect = hasSourceRect ? CGRect(x: srcX, y: srcY, width: srcW, height: srcH) : nil
    let clampedQuality = min(1.0, max(0.1, jpegQuality))

    BridgeState.shared.withShareableContent { content, error in
        guard let content = content, error == nil else {
            once.fire(bytes: nil, errCode: 2)
            return
        }
        guard let display = content.displays.first(where: { $0.displayID == displayId }) else {
            BridgeState.shared.invalidateContentCache()
            once.fire(bytes: nil, errCode: 3)
            return
        }
        let excludedIds = BridgeState.shared.excludedWindowIds()
        let excludedWindows = content.windows.filter { excludedIds.contains($0.windowID) }
        let filter = SCContentFilter(display: display, excludingWindows: excludedWindows)
        let config = SCStreamConfiguration()
        config.width = max(1, Int(outW))
        config.height = max(1, Int(outH))
        config.showsCursor = true
        config.pixelFormat = kCVPixelFormatType_32BGRA
        config.colorSpaceName = CGColorSpace.sRGB
        config.backgroundColor = opaqueBlackColor
        let ew = max(1.0, Double(outW))
        let eh = max(1.0, Double(outH))
        if let sr = sourceRect {
            let origin = display.frame.origin
            config.sourceRect = CGRect(
                x: sr.origin.x - origin.x,
                y: sr.origin.y - origin.y,
                width: sr.size.width,
                height: sr.size.height
            )
            config.destinationRect = CGRect(x: 0, y: 0, width: ew, height: eh)
        } else {
            let srcW = max(1.0, Double(display.frame.size.width))
            let srcH = max(1.0, Double(display.frame.size.height))
            let fit = min(ew / srcW, eh / srcH)
            let contentW = min(srcW * fit, ew)
            let contentH = min(srcH * fit, eh)
            let contentX = max((ew - contentW) * 0.5, 0.0)
            let contentY = max((eh - contentH) * 0.5, 0.0)
            config.destinationRect = CGRect(
                x: contentX,
                y: contentY,
                width: contentW,
                height: contentH
            )
        }
        SCScreenshotManager.captureImage(contentFilter: filter, configuration: config) { image, capError in
            guard let image = image, capError == nil else {
                BridgeState.shared.invalidateContentCache()
                once.fire(bytes: nil, errCode: 4)
                return
            }
            guard let redacted = paintBlackBoxes(image, packedRects: packedRects),
                  let jpeg = encodeJPEG(redacted, quality: clampedQuality) else {
                once.fire(bytes: nil, errCode: 5)
                return
            }
            once.fire(bytes: jpeg, errCode: 0)
        }
    }
}

@_cdecl("autarky_macos_hid_move")
public func autarky_macos_hid_move(_ x: Double, _ y: Double) -> Int32 {
    if !CGPreflightPostEventAccess() { return 1 }
    guard let src = makeTaggedSource(),
          let ev = CGEvent(
              mouseEventSource: src,
              mouseType: .mouseMoved,
              mouseCursorPosition: CGPoint(x: x, y: y),
              mouseButton: .left
          ) else {
        return 3
    }
    ev.setIntegerValueField(.eventSourceUserData, value: magicTag)
    ev.post(tap: .cghidEventTap)
    return 0
}

@_cdecl("autarky_macos_hid_mouse_drag")
public func autarky_macos_hid_mouse_drag(_ x: Double, _ y: Double, _ button: UInt8) -> Int32 {
    if !CGPreflightPostEventAccess() { return 1 }
    let mouseButton: CGMouseButton
    let eventType: CGEventType
    switch button {
    case 0:
        mouseButton = .left
        eventType = .leftMouseDragged
    case 1:
        mouseButton = .right
        eventType = .rightMouseDragged
    default:
        mouseButton = .center
        eventType = .otherMouseDragged
    }
    guard let src = makeTaggedSource(),
          let ev = CGEvent(
              mouseEventSource: src,
              mouseType: eventType,
              mouseCursorPosition: CGPoint(x: x, y: y),
              mouseButton: mouseButton
          ) else {
        return 3
    }
    ev.setIntegerValueField(.eventSourceUserData, value: magicTag)
    ev.post(tap: .cghidEventTap)
    return 0
}

@_cdecl("autarky_macos_hid_mouse_button")
public func autarky_macos_hid_mouse_button(
    _ x: Double,
    _ y: Double,
    _ button: UInt8,
    _ isDown: Bool,
    _ clickCount: Int64
) -> Int32 {
    if !CGPreflightPostEventAccess() { return 1 }
    let mouseButton: CGMouseButton
    let eventType: CGEventType
    switch button {
    case 0:
        mouseButton = .left
        eventType = isDown ? .leftMouseDown : .leftMouseUp
    case 1:
        mouseButton = .right
        eventType = isDown ? .rightMouseDown : .rightMouseUp
    default:
        mouseButton = .center
        eventType = isDown ? .otherMouseDown : .otherMouseUp
    }
    guard let src = makeTaggedSource(),
          let ev = CGEvent(
              mouseEventSource: src,
              mouseType: eventType,
              mouseCursorPosition: CGPoint(x: x, y: y),
              mouseButton: mouseButton
          ) else {
        return 3
    }
    ev.setIntegerValueField(.mouseEventClickState, value: max(1, clickCount))
    ev.setIntegerValueField(.eventSourceUserData, value: magicTag)
    ev.post(tap: .cghidEventTap)
    return 0
}

@_cdecl("autarky_macos_hid_scroll")
public func autarky_macos_hid_scroll(
    _ x: Double,
    _ y: Double,
    _ deltaX: Int32,
    _ deltaY: Int32
) -> Int32 {
    if !CGPreflightPostEventAccess() { return 1 }
    let moveCode = autarky_macos_hid_move(x, y)
    if moveCode != 0 { return moveCode }
    guard let src = makeTaggedSource(),
          let ev = CGEvent(
              scrollWheelEvent2Source: src,
              units: .pixel,
              wheelCount: 2,
              wheel1: deltaY,
              wheel2: deltaX,
              wheel3: 0
          ) else {
        return 3
    }
    ev.setIntegerValueField(.eventSourceUserData, value: magicTag)
    ev.post(tap: .cghidEventTap)
    return 0
}

@_cdecl("autarky_macos_hid_key")
public func autarky_macos_hid_key(_ keyCode: UInt16, _ flags: UInt64, _ isDown: Bool) -> Int32 {
    if !CGPreflightPostEventAccess() { return 1 }
    if isDown && IsSecureEventInputEnabled() { return 2 }
    guard let src = makeTaggedSource(),
          let ev = CGEvent(keyboardEventSource: src, virtualKey: CGKeyCode(keyCode), keyDown: isDown) else {
        return 3
    }
    ev.flags = CGEventFlags(rawValue: flags)
    ev.setIntegerValueField(.eventSourceUserData, value: magicTag)
    ev.post(tap: .cghidEventTap)
    return 0
}

@_cdecl("autarky_macos_hid_type_utf16")
public func autarky_macos_hid_type_utf16(_ units: UnsafePointer<UInt16>?, _ len: Int) -> Int32 {
    if !CGPreflightPostEventAccess() { return 1 }
    if IsSecureEventInputEnabled() { return 2 }
    guard let units = units, len > 0 else { return 0 }
    if len > 20 { return 3 }
    guard let src = makeTaggedSource(),
          let down = CGEvent(keyboardEventSource: src, virtualKey: 0, keyDown: true),
          let up = CGEvent(keyboardEventSource: src, virtualKey: 0, keyDown: false) else {
        return 3
    }
    down.keyboardSetUnicodeString(stringLength: len, unicodeString: units)
    up.keyboardSetUnicodeString(stringLength: len, unicodeString: units)
    down.setIntegerValueField(.eventSourceUserData, value: magicTag)
    up.setIntegerValueField(.eventSourceUserData, value: magicTag)
    down.post(tap: .cghidEventTap)
    up.post(tap: .cghidEventTap)
    return 0
}

@_cdecl("autarky_macos_overlay_apply_json")
public func autarky_macos_overlay_apply_json(
    _ jsonPtr: UnsafePointer<UInt8>?,
    _ jsonLen: Int
) -> Int32 {
    guard let jsonPtr = jsonPtr, jsonLen > 0 else { return 3 }
    let data = Data(bytes: jsonPtr, count: jsonLen)
    guard let cmd = try? JSONDecoder().decode(OverlayCommandDTO.self, from: data) else {
        return 3
    }
    if !autarky_macos_is_gui_session() {
        return 2
    }
    BridgeState.shared.lock.lock()
    let ready = BridgeState.shared.appInitialized
    BridgeState.shared.lock.unlock()
    if !ready {
        return 2
    }
    DispatchQueue.main.async {
        applyOverlayOnMain(cmd)
    }
    return 0
}

@_cdecl("autarky_macos_event_tap_create")
public func autarky_macos_event_tap_create(
    _ ctx: UnsafeMutableRawPointer?,
    _ onTakeover: @escaping TakeoverCallback,
    _ onHotkey: @escaping TakeoverCallback
) -> UnsafeMutableRawPointer {
    let handle = EventTapHandle(ctx: ctx, onTakeover: onTakeover, onHotkey: onHotkey)
    return Unmanaged.passRetained(handle).toOpaque()
}

@_cdecl("autarky_macos_event_tap_run_handle")
public func autarky_macos_event_tap_run_handle(
    _ handlePtr: UnsafeMutableRawPointer?,
    _ readyCtx: UnsafeMutableRawPointer?,
    _ onReady: @escaping TapReadyCallback
) -> Int32 {
    guard let handlePtr = handlePtr else {
        onReady(readyCtx, 3)
        return 3
    }
    let handle = Unmanaged<EventTapHandle>.fromOpaque(handlePtr).takeUnretainedValue()
    if !CGPreflightListenEventAccess() {
        onReady(readyCtx, 1)
        return 1
    }

    let mask: CGEventMask =
        (1 << CGEventType.mouseMoved.rawValue)
        | (1 << CGEventType.leftMouseDown.rawValue)
        | (1 << CGEventType.leftMouseUp.rawValue)
        | (1 << CGEventType.rightMouseDown.rawValue)
        | (1 << CGEventType.rightMouseUp.rawValue)
        | (1 << CGEventType.otherMouseDown.rawValue)
        | (1 << CGEventType.otherMouseUp.rawValue)
        | (1 << CGEventType.leftMouseDragged.rawValue)
        | (1 << CGEventType.rightMouseDragged.rawValue)
        | (1 << CGEventType.otherMouseDragged.rawValue)
        | (1 << CGEventType.scrollWheel.rawValue)
        | (1 << CGEventType.keyDown.rawValue)
        | (1 << CGEventType.keyUp.rawValue)
        | (1 << CGEventType.flagsChanged.rawValue)

    handle.lock.lock()
    if handle.stopped {
        handle.lock.unlock()
        onReady(readyCtx, 0)
        return 0
    }
    handle.lock.unlock()

    guard let tap = CGEvent.tapCreate(
        tap: .cgSessionEventTap,
        place: .headInsertEventTap,
        options: .listenOnly,
        eventsOfInterest: mask,
        callback: eventTapCallback,
        userInfo: handlePtr
    ) else {
        onReady(readyCtx, 2)
        return 2
    }

    guard let source = CFMachPortCreateRunLoopSource(kCFAllocatorDefault, tap, 0) else {
        CGEvent.tapEnable(tap: tap, enable: false)
        CFMachPortInvalidate(tap)
        onReady(readyCtx, 3)
        return 3
    }

    let rl = CFRunLoopGetCurrent()
    handle.lock.lock()
    if handle.stopped {
        handle.lock.unlock()
        CGEvent.tapEnable(tap: tap, enable: false)
        CFMachPortInvalidate(tap)
        onReady(readyCtx, 0)
        return 0
    }
    handle.port = tap
    handle.runLoop = rl
    handle.lock.unlock()

    CFRunLoopAddSource(rl, source, .commonModes)
    CGEvent.tapEnable(tap: tap, enable: true)
    onReady(readyCtx, 0)
    CFRunLoopRun()

    CGEvent.tapEnable(tap: tap, enable: false)
    CFMachPortInvalidate(tap)
    handle.lock.lock()
    handle.port = nil
    handle.runLoop = nil
    handle.lock.unlock()
    return 0
}

@_cdecl("autarky_macos_event_tap_stop_handle")
public func autarky_macos_event_tap_stop_handle(_ handlePtr: UnsafeMutableRawPointer?) {
    guard let handlePtr = handlePtr else { return }
    let handle = Unmanaged<EventTapHandle>.fromOpaque(handlePtr).takeUnretainedValue()
    handle.lock.lock()
    handle.stopped = true
    let rl = handle.runLoop
    handle.lock.unlock()
    if let rl = rl {
        CFRunLoopPerformBlock(rl, CFRunLoopMode.commonModes.rawValue) {
            CFRunLoopStop(rl)
        }
        CFRunLoopWakeUp(rl)
        CFRunLoopStop(rl)
    }
}

@_cdecl("autarky_macos_event_tap_destroy_handle")
public func autarky_macos_event_tap_destroy_handle(_ handlePtr: UnsafeMutableRawPointer?) {
    guard let handlePtr = handlePtr else { return }
    Unmanaged<EventTapHandle>.fromOpaque(handlePtr).release()
}
