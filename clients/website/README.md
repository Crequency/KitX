# KitX Website

KitX 官网前端（Flutter Web），位于 KitX monorepo 的 `clients/website/`。

## 入口与静态资源

- Dart 入口：`lib/main.dart`（`MainApp` → `GetMaterialApp` → `NavigationPage`）。
- Web 外壳：`web/index.html`；其中 `<base href="$FLUTTER_BASE_HREF">` 由 `flutter build web --base-href` 替换。页面内引用的样式、脚本、图标都相对这个 base 解析。
- Flutter 启动模板：`web/flutter_bootstrap.js`（`{{flutter_js}}` / `{{flutter_build_config}}` 占位符由 Flutter 工具注入，不要手改成静态值）。
- 自定义静态资源：`web/styles/`、`web/scripts/`、`web/sub/wasmerr/`、`web/icons/`、`web/favicon.png`。
- Flutter 资源：`assets/`（`KitX-Icon-192x-margin-2x.png`、`ThirdParty/fdroid-logo.*`）。
- 应用名与版本：`pubspec.yaml` 的 `kitx_website` / `1.2.2`。
- 依赖锁：`pubspec.lock`（不要删除；修改依赖后用 Flutter/Dart 自带工具更新）。

## 构建（已在 Flutter 3.47.7 / Dart 3.13.5 验证）

在 `clients/website` 下使用 Flutter SDK。2026-12-17 在本机 Flutter 3.47.7（stable，Dart 3.13.5）验证通过；仓库尚未固定工具链版本。`pubspec.lock` 已按该 SDK 更新（Dart >=3.11.0-0）。

```powershell
flutter pub get
flutter build web --release --wasm --no-tree-shake-icons --no-web-resources-cdn --base-href "/"
```

产物在 `build/web/`（已被 `.gitignore` 忽略）。如果站点部署在子路径，把 `--base-href` 改成对应的、以 `/` 开头和结尾的路径。

`lib/common/build/app_build_timestamp.g.dart` 是仓库中已有的生成文件。`build_runner` 生成器目前的配置/写法仍有疑问（详见 relaunch 的 `records/m0-website.md`），首次验证构建时不要默认运行 `dart run build_runner build`。


## 测试

- 静态分析：`flutter analyze`（Flutter 3.47.7 下 `No issues found!`，exit 0）。`flutter pub get` 自动在 `analysis_options.yaml` 加了 `build/**`、`web/**` 两条 exclude。
- 纯 VM 测试：`flutter test` → `test/translations_test.dart` 1 项通过（中英文翻译键一致）。
- 浏览器 Widget 冒烟测试（2 项）：`flutter test --platform chrome`。`test/widget_test.dart` 标注 `@TestOn('browser')`，因为 `MainApp` / `NavigationPage` 依赖 `dart:js_interop` 与 `package:web`，默认 VM 无法加载。
- **Flutter 3.47.7 Windows 已知测试服务器问题**：`--platform chrome` 加载阶段请求 `/canvaskit/chromium/*` 时 404 并停在 `loading`。原因是测试服务器用 `path.fromUri` 得到反斜杠路径而匹配失败。本地验证的临时绕过：在 `test/canvaskit` 建一个指向 `<FLUTTER_ROOT>\bin\cache\flutter_web_sdk\canvaskit` 的 junction（让测试目录的静态回退提供文件），跑完立即删除，不要把 CanvasKit 资产提交进仓库。Linux 上是否同样存在此问题未验证；详见 relaunch `records/m0-website.md` 的验证记录。

### 可选的 CDN 资源优化

`optimize.ps1` 只处理上一次 `flutter build web` 的产物，并会就地改写 `build/web` 里的静态资源引用（哈希化/外链化）。必须先完成构建，并显式给出以 `/` 结尾的资源根地址：

```powershell
pwsh ./optimize.ps1 -AssetBase "https://cdn.example.com/kitx-website/"
```

旧独立仓库的 `build.ps1` / `deploy.ps1` 已被排除出 monorepo（它们会 `git add`/`commit`/`stash` 并推送到旧部署分支和旧主机，见历史归档标签）。本目录不包含上传、提交或推送脚本，构建与后续发布应由独立的 CI/发布流程负责。
