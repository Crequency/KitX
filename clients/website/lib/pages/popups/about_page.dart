import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:kitx_website/common/build/app_build_timestamp.g.dart';
import 'package:package_info_plus/package_info_plus.dart';

class AboutPage extends StatefulWidget {
  const AboutPage({Key? key}) : super(key: key);

  @override
  State<AboutPage> createState() => _AboutPageState();
}

class _AboutPageState extends State<AboutPage> {
  final appName = ''.obs;
  final packageName = ''.obs;
  final version = ''.obs;
  final buildNumber = ''.obs;

  @override
  void initState() {
    super.initState();
    _loadPackageInfo();
  }

  Future<void> _loadPackageInfo() async {
    final packageInfo = await PackageInfo.fromPlatform();
    appName.value = packageInfo.appName;
    packageName.value = packageInfo.packageName;
    version.value = packageInfo.version;
    buildNumber.value = packageInfo.buildNumber;
  }

  @override
  Widget build(BuildContext context) {
    Map<String, RxString> aboutInfo = {
      'App Name': appName,
      'Package Name': packageName,
      'Version': version,
      'Build Number': buildNumber,
      'Build Timestamp': '$lastAppBuildTimestamp'.obs,
      'Build Date': DateTime.fromMillisecondsSinceEpoch(lastAppBuildTimestamp).toLocal().toString().obs,
    };

    return Scaffold(
      appBar: AppBar(
        title: Text('About_Page'.tr),
      ),
      body: Center(
        child: Container(
          width: 500,
          margin: const EdgeInsets.all(30),
          child: Card(
            clipBehavior: Clip.antiAliasWithSaveLayer,
            child: SelectableRegion(
              selectionControls: materialTextSelectionControls,
              child: Container(
                margin: const EdgeInsets.all(30),
                child: Column(
                  mainAxisSize: MainAxisSize.min,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    const Text(
                      'About',
                      style: TextStyle(
                        fontSize: 20,
                        fontWeight: FontWeight.bold,
                      ),
                    ),
                    const SizedBox(height: 20),
                    Table(
                      columnWidths: const {
                        0: IntrinsicColumnWidth(),
                        1: FixedColumnWidth(30),
                        2: FlexColumnWidth(),
                      },
                      children: aboutInfo.entries
                          .map(
                            (entry) => TableRow(
                              children: [
                                Padding(
                                  padding: const EdgeInsets.symmetric(vertical: 4),
                                  child: Text(
                                    '${entry.key}:',
                                    style: const TextStyle(fontSize: 16, fontWeight: FontWeight.w500),
                                  ),
                                ),
                                const SizedBox(width: 30),
                                Padding(
                                  padding: const EdgeInsets.symmetric(vertical: 4),
                                  child: Obx(
                                    () => Text(
                                      entry.value.value,
                                      style: const TextStyle(fontSize: 16),
                                    ),
                                  ),
                                ),
                              ],
                            ),
                          )
                          .toList(),
                    ),
                  ],
                ),
              ),
            ),
          ),
        ),
      ),
    );
  }
}
