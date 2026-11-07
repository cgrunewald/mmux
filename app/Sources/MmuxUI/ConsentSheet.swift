// The apps consent sheet (harness/apps/CONTRACTS.md §9.4, §12.3): per machine, the roles, grants,
// talk rules, drivers and secrets an app asks for; untick a grant, then Approve or Cancel
// (`Intent::AppConsentAnswer{app, approved, deselected}`). Ids: `sheet.consent`,
// `sheet.consent.grant:<node>:<grant>`, `sheet.consent.approve`, `sheet.consent.cancel`.
// f01c: decode types and the callback entry point; the sheet is f37's (`// stub: f37`).
import AppKit

/// Core `ViewModel.consent` (`ConsentView`).
public struct ConsentSheetModel: Codable, Equatable, Sendable {
    public struct Grant: Codable, Equatable, Sendable {
        public var id: String
        public var node: String?
        public var grant: String?
        public var checked: Bool?
    }
    public var id: String
    public var app: String?
    public var version: String?
    public var grants: [Grant]?
    public var warnings: [String]?
    public var approve_id: String?
    public var cancel_id: String?
}

public enum ConsentSheet {
    /// `app_consent` callback kind (Effect::AppConsentPrompt JSON `{plan}`).
    public static func present(_ json: String) {
        _ = json // stub: f37
    }
}
