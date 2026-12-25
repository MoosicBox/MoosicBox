//! iOS apps for the `UIKit` and `SwiftUI` toolkits: an app folder generated into
//! the target directory (Swift, `Info.plist`, icons, the plugins' Swift),
//! built with the toolkit's `build-app.sh` (no Xcode project).

use std::{fmt::Write as _, path::PathBuf, process::Command};

use anyhow::{Context as _, Result};

use crate::{
    BuildOptions, Toolkit,
    files::{self, string_literal, xml},
    icons::Icon,
    project::Project,
};

/// iOS's icon files: name and size in pixels.
pub const ICONS: &[(&str, u32)] = &[
    ("AppIcon60x60@2x.png", 120),
    ("AppIcon60x60@3x.png", 180),
    ("AppIcon76x76@2x~ipad.png", 152),
    ("AppIcon83.5x83.5@2x~ipad.png", 167),
];

/// The executable's name: the app's name in letters and digits.
pub fn executable(project: &Project) -> String {
    let name = project
        .name()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>();
    if name.is_empty() {
        "App".to_owned()
    } else {
        name
    }
}

/// The app's and its plugins' background modes and frameworks.
pub fn modes_and_frameworks(project: &Project) -> (Vec<String>, Vec<String>) {
    let mut modes = project.config.ios.background_modes.clone();
    let mut frameworks = project.config.ios.frameworks.clone();
    for plugin in &project.plugins {
        if let Some(ios) = &plugin.config.ios {
            modes.extend(ios.background_modes.iter().cloned());
            frameworks.extend(ios.frameworks.iter().cloned());
        }
    }
    modes.sort();
    modes.dedup();
    frameworks.sort();
    frameworks.dedup();
    (modes, frameworks)
}

pub fn min_version(project: &Project) -> String {
    project
        .config
        .ios
        .min_version
        .clone()
        .unwrap_or_else(|| "16.0".to_owned())
}

/// Generates the app folder for `toolkit` and returns it.
pub fn generate(project: &Project, toolkit: Toolkit, options: &BuildOptions) -> Result<PathBuf> {
    let dir = project.build_dir(toolkit.name()).join("app");
    files::write(&dir.join("Info.plist"), info_plist(project, options))?;
    files::write(&dir.join("App.swift"), app_swift(project, toolkit))?;
    files::write(&dir.join("GeneratedPlugins.swift"), registry(project))?;
    for plugin in &project.plugins {
        if let Some(ios) = &plugin.config.ios {
            for source in files::files_with(&plugin.dir.join(&ios.source), "swift")? {
                let name = source
                    .file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
                files::write(
                    &dir.join(format!("Plugin_{}_{name}", plugin.config.name)),
                    std::fs::read(&source)?,
                )?;
            }
        }
    }
    if let Some(icon) = &project.config.icon {
        let icon = Icon::load(&project.path(icon))?;
        for (name, size) in ICONS {
            files::write(&dir.join("Resources").join(name), icon.png(*size)?)?;
        }
    }
    Ok(dir)
}

/// Generates the app folder and builds the simulator app.
pub fn build(project: &Project, toolkit: Toolkit, options: &BuildOptions) -> Result<PathBuf> {
    let dir = generate(project, toolkit, options)?;
    let toolkit_dir = Project::require(project.ios_toolkit.as_ref(), "hyperchad_renderer_ios")?;
    let name = executable(project);
    let mut command = Command::new(toolkit_dir.join("build-app.sh"));
    command
        .args(["--workspace"])
        .arg(&project.workspace)
        .args(["--crate", &project.package, "--app"])
        .arg(&dir)
        .args(["--name", &name]);
    if options.release {
        command.arg("--release");
    }
    let (_, frameworks) = modes_and_frameworks(project);
    for framework in frameworks {
        command.args(["--framework", &framework]);
    }
    let features = project.features(toolkit.name());
    if !features.is_empty() {
        command.args([
            "--cargo-arg",
            "--features",
            "--cargo-arg",
            &features.join(","),
        ]);
    }
    files::run(&mut command)?;
    let built = project
        .workspace
        .join("target/ios")
        .join(format!("{name}.app"));
    let out = project
        .out_dir()
        .join(format!("{}-{}.app", project.package, toolkit.name()));
    let _ = std::fs::remove_dir_all(&out);
    files::copy_dir(&built, &out).with_context(|| format!("copying {}", built.display()))?;
    Ok(out)
}

fn info_plist(project: &Project, options: &BuildOptions) -> String {
    let (modes, _) = modes_and_frameworks(project);
    let mut extra = String::new();
    if !modes.is_empty() {
        extra.push_str("\t<key>UIBackgroundModes</key>\n\t<array>\n");
        for mode in modes {
            let _ = writeln!(extra, "\t\t<string>{}</string>", xml(&mode));
        }
        extra.push_str("\t</array>\n");
    }
    if project.config.icon.is_some() {
        extra.push_str(ICON_KEYS);
    }
    if !project.config.url_schemes.is_empty() {
        let _ = write!(
            extra,
            "\t<key>CFBundleURLTypes</key>\n\t<array>\n\t\t<dict>\n\t\t\t<key>CFBundleURLName</key>\n\t\t\t<string>{}</string>\n\t\t\t<key>CFBundleURLSchemes</key>\n\t\t\t<array>\n",
            xml(&project.ios_id())
        );
        for scheme in &project.config.url_schemes {
            let _ = writeln!(extra, "\t\t\t\t<string>{}</string>", xml(scheme));
        }
        extra.push_str("\t\t\t</array>\n\t\t</dict>\n\t</array>\n");
    }
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<!-- Generated by hyperchad-app: changes here are lost on the next build. -->
<plist version="1.0">
<dict>
	<key>CFBundleDevelopmentRegion</key>
	<string>en</string>
	<key>CFBundleDisplayName</key>
	<string>{display_name}</string>
	<key>CFBundleExecutable</key>
	<string>{executable}</string>
	<key>CFBundleIdentifier</key>
	<string>{id}</string>
	<key>CFBundleInfoDictionaryVersion</key>
	<string>6.0</string>
	<key>CFBundleName</key>
	<string>{name}</string>
	<key>CFBundlePackageType</key>
	<string>APPL</string>
	<key>CFBundleShortVersionString</key>
	<string>{version}</string>
	<key>CFBundleVersion</key>
	<string>{build}</string>
	<key>CFBundleSupportedPlatforms</key>
	<array>
		<string>iPhoneSimulator</string>
	</array>
	<key>LSRequiresIPhoneOS</key>
	<true/>
	<key>MinimumOSVersion</key>
	<string>{min}</string>
	<key>UIApplicationSceneManifest</key>
	<dict>
		<key>UIApplicationSupportsMultipleScenes</key>
		<false/>
	</dict>
	<key>UIDeviceFamily</key>
	<array>
		<integer>1</integer>
		<integer>2</integer>
	</array>
	<key>UILaunchScreen</key>
	<dict/>
	<key>UISupportedInterfaceOrientations</key>
	<array>
		<string>UIInterfaceOrientationPortrait</string>
		<string>UIInterfaceOrientationLandscapeLeft</string>
		<string>UIInterfaceOrientationLandscapeRight</string>
	</array>
{extra}</dict>
</plist>
"#,
        name = xml(&project.name()),
        display_name = xml(&project.ios_display_name()),
        executable = xml(&executable(project)),
        id = xml(&project.ios_id()),
        version = xml(options.version_name.as_deref().unwrap_or(&project.version)),
        build = options.version_code,
        min = xml(&min_version(project)),
    )
}

const ICON_KEYS: &str = "\t<key>CFBundleIcons</key>\n\t<dict>\n\t\t<key>CFBundlePrimaryIcon</key>\n\t\t<dict>\n\t\t\t<key>CFBundleIconFiles</key>\n\t\t\t<array>\n\t\t\t\t<string>AppIcon60x60</string>\n\t\t\t</array>\n\t\t</dict>\n\t</dict>\n\t<key>CFBundleIcons~ipad</key>\n\t<dict>\n\t\t<key>CFBundlePrimaryIcon</key>\n\t\t<dict>\n\t\t\t<key>CFBundleIconFiles</key>\n\t\t\t<array>\n\t\t\t\t<string>AppIcon60x60</string>\n\t\t\t\t<string>AppIcon76x76</string>\n\t\t\t\t<string>AppIcon83.5x83.5</string>\n\t\t\t</array>\n\t\t</dict>\n\t</dict>\n";

/// The Swift registering the app's platform plugins.
pub fn registry(project: &Project) -> String {
    let mut registrations = String::new();
    for plugin in &project.plugins {
        if let Some(ios) = &plugin.config.ios {
            for class in &ios.classes {
                let _ = writeln!(
                    registrations,
                    "        HyperChadPlugins.shared.register({class}())"
                );
            }
        }
    }
    format!(
        "// Generated by hyperchad-app: the app's platform plugins.\n\nenum GeneratedPlugins {{\n    static func register() {{\n{registrations}    }}\n}}\n"
    )
}

/// The Swift mapping a link to one of the app's pages (see
/// `AppConfig::url_schemes`).
pub fn link_function(project: &Project) -> String {
    let schemes = project
        .config
        .url_schemes
        .iter()
        .map(|scheme| string_literal(scheme))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        r#"/// The app's page a link names (`scheme://host/path?query` is `/host/path?query`), if it's one of the app's.
func hyperChadLink(_ url: URL) -> String? {{
    let schemes: Set<String> = [{schemes}]
    guard let scheme = url.scheme, schemes.contains(scheme),
          let components = URLComponents(url: url, resolvingAgainstBaseURL: false)
    else {{ return nil }}
    let path = "/" + (url.host ?? "") + components.percentEncodedPath
    return components.percentEncodedQuery.map {{ "\(path)?\($0)" }} ?? path
}}"#
    )
}

fn app_swift(project: &Project, toolkit: Toolkit) -> String {
    let root = if toolkit == Toolkit::IosSwiftui {
        SWIFTUI_ROOT
    } else {
        UIKIT_ROOT
    };
    APP_SWIFT
        .replace("{{ROOT}}", root)
        .replace("{{NAME}}", &string_literal(&project.name()))
        .replace("{{ID}}", &string_literal(&project.ios_id()))
        .replace("{{LINK}}", &link_function(project))
}

const APP_SWIFT: &str = r"// Generated by hyperchad-app: changes here are lost on the next build.
import SwiftUI
import UIKit

@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _: UIApplication,
        didFinishLaunchingWithOptions _: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        GeneratedPlugins.register()
        HyperChadPlugins.shared.attach()
        return true
    }

    func application(_: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        HyperChadPlugins.shared.didRegisterForRemoteNotifications(deviceToken: deviceToken)
    }

    func application(_: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        HyperChadPlugins.shared.didFailToRegisterForRemoteNotifications(error: error)
    }

    func application(
        _: UIApplication,
        didReceiveRemoteNotification userInfo: [AnyHashable: Any],
        fetchCompletionHandler completionHandler: @escaping (UIBackgroundFetchResult) -> Void
    ) {
        HyperChadPlugins.shared.didReceiveRemoteNotification(userInfo)
        completionHandler(.newData)
    }

    func application(
        _: UIApplication,
        configurationForConnecting session: UISceneSession,
        options _: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let configuration = UISceneConfiguration(name: nil, sessionRole: session.role)
        configuration.delegateClass = SceneDelegate.self
        return configuration
    }
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private var send: ((Input) -> Void)?

    func scene(_ scene: UIScene, willConnectTo _: UISceneSession, options: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
{{ROOT}}
        window.makeKeyAndVisible()
        self.window = window
        // Plugins open pages (a notification's tap) through the window too.
        HyperChadPlugins.shared.setPageOpener { [weak self] page in self?.send?(.open(url: page)) }
        options.urlContexts.first.map { open($0.url) }
    }

    func scene(_: UIScene, openURLContexts contexts: Set<UIOpenURLContext>) {
        contexts.first.map { open($0.url) }
    }

    private func open(_ url: URL) {
        if HyperChadPlugins.shared.open(url: url) { return }
        if let page = hyperChadLink(url) { send?(.open(url: page)) }
    }
}

{{LINK}}
";

const UIKIT_ROOT: &str = r"        let controller = HyperChadViewController()
        controller.hyperChad.onTitle = { scene.title = $0 ?? {{NAME}} }
        #if DEBUG
        // Scripts drive debug builds on a simulator (HyperChad's `drive.sh`).
        controller.hyperChad.listenForAutomation({{ID}})
        #endif
        send = { [weak controller] in controller?.hyperChad.send($0) }
        window.rootViewController = controller";

const SWIFTUI_ROOT: &str = r"        let model = HyperChadModel()
        #if DEBUG
        // Scripts drive debug builds on a simulator (HyperChad's `drive.sh`).
        model.listenForAutomation({{ID}})
        #endif
        send = { model.session.send($0) }
        window.rootViewController = UIHostingController(
            rootView: HyperChadSwiftUIView(model: model, onTitle: { scene.title = $0 ?? {{NAME}} })
        )";
