// Hand-written conveniences over the generated bindings (Generated/MmuxClient.swift).
import Foundation

extension PaneStream {
    /// `for await event in pane.events { … }`: ends after the last event
    /// (`.exited`, `.detached`, `.failed`). One consumer per stream.
    public var events: AsyncStream<PaneEvent> {
        AsyncStream { continuation in
            let task = Task {
                while let event = await self.nextEvent() {
                    continuation.yield(event)
                }
                continuation.finish()
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }

    /// Send UTF-8 text (e.g. a pasted string). Keys go through Ghostty's key encoder → `input(bytes:)`.
    public func send(_ text: String) async throws {
        try await input(bytes: Data(text.utf8))
    }
}

extension Connection {
    /// `for await event in connection.hostEvents { … }` (state, list changes, titles, agent badges).
    public var hostEvents: AsyncStream<HostEvent> {
        AsyncStream { continuation in
            let task = Task {
                while let event = await self.nextHostEvent() {
                    continuation.yield(event)
                }
                continuation.finish()
            }
            continuation.onTermination = { _ in task.cancel() }
        }
    }
}

extension ConnectConfig {
    /// Defaults for everything but the name shown on the host.
    public init(clientName: String) {
        self.init(clientName: clientName, connectTimeoutMs: nil, callTimeoutMs: nil)
    }
}
