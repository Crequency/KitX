import 'package:community_material_icon/community_material_icon.dart';
import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:kitx_website/pages/controls/download_items_block.dart';
import 'package:kitx_website/pages/controls/download_pages/platform_android.dart';
import 'package:kitx_website/pages/controls/download_pages/platform_ios.dart';
import 'package:kitx_website/pages/controls/download_pages/platform_linux.dart';
import 'package:kitx_website/pages/controls/download_pages/platform_macos.dart';
import 'package:kitx_website/pages/controls/download_pages/platform_windows.dart';
import 'package:kitx_website/pages/controls/list_tile_item.dart';
import 'package:kitx_website/pages/controls/standard_platform_item.dart';
import 'package:kitx_website/pages/popups/about_page.dart';
import 'package:kitx_website/utils/global.dart';
import 'package:kitx_website/utils/open_link.dart';
import 'package:web/web.dart' as web;

var downloadSource = 'GitHub'.obs;

void downloadFile(String url) {
  Future.delayed(
    Duration.zero,
    () {
      web.window.open(url, '_blank', 'Download');
    },
  );
}

void beginDownload(BuildContext context, String id) {
  Get.back();

  if (id.contains('.pubxml')) id = id.replaceAll('.pubxml', '');

  var fileName = 'kitx-$id.7z';

  if (id.endsWith('apk')) {
    fileName = id;
  }

  var url = '';

  switch (downloadSource.value) {
    case 'GitHub':
      url = 'https://github.com/Crequency/KitX/releases/latest/download/$fileName';
      break;
    case 'Gitee':
      // ToDo: Add Gitee download source
      break;
    case 'Crequency':
      var source = 'https://dl.catrol.cn/kitx';
      url = '$source/latest/$fileName';
      break;
  }

  Get.snackbar(
    'Download_Begin'.tr,
    url,
    icon: const Icon(Icons.download),
    shouldIconPulse: true,
    snackPosition: SnackPosition.BOTTOM,
    duration: const Duration(seconds: 3),
    margin: EdgeInsets.all(30),
  );

  downloadFile(url);
}

void showItemsDialog(BuildContext context, List<Widget> items) {
  app.delay(
    () => showDialog(
      context: context,
      builder: (context) => AlertDialog(
        content: Container(
          width: MediaQuery.of(context).size.width < 600 ? MediaQuery.of(context).size.width * 0.9 : 600,
          margin: EdgeInsets.all(30),
          child: ListView(
            shrinkWrap: true,
            physics: const NeverScrollableScrollPhysics(),
            children: items,
          ),
        ),
      ),
    ),
    100,
  );
}

var backToHome = () {};

class DownloadList extends StatelessWidget {
  const DownloadList({Key? key}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    var runtimes = ['dotnet 8'];

    const tilesPadding = 15.0;

    const heroIconSize = 168.0;

    const hideIconColor = true;

    const downloadItemTileBottomPadding = 6.5;

    var pageController = PageController();

    var index = 0.obs;

    var navigateTo = (int x) {
      if (x != 0) index.value = x;

      pageController.animateToPage(
        x > 0 ? 1 : 0,
        duration: const Duration(milliseconds: 300),
        curve: Curves.easeInOutCubic,
      );
    };

    backToHome = () => navigateTo(0);

    var controller = TextEditingController(text: downloadSource.value);
    controller.addListener(() => controller.text = downloadSource.value);
    var sourceSwitcherBorderSide = BorderSide(color: Theme.of(context).colorScheme.primary, width: 2);
    var sourceSwitcher = Padding(
      padding: EdgeInsets.only(top: tilesPadding),
      child: Center(
        child: Wrap(
          spacing: 20,
          runSpacing: 20,
          crossAxisAlignment: WrapCrossAlignment.center,
          children: [
            Text('Download_SelectDownloadSource'.tr),
            Obx(
              () => DropdownMenu<String>(
                width: 200,
                initialSelection: downloadSource.value,
                controller: controller,
                leadingIcon: switch (downloadSource.value) {
                  "GitHub" => const Icon(CommunityMaterialIcons.github),
                  "Crequency" => const Icon(CommunityMaterialIcons.web),
                  _ => const Icon(CommunityMaterialIcons.web),
                },
                trailingIcon: const Icon(Icons.arrow_drop_down),
                inputDecorationTheme: InputDecorationTheme(
                  contentPadding: const EdgeInsets.symmetric(horizontal: 16, vertical: 10),
                  border: OutlineInputBorder(
                    borderRadius: BorderRadius.circular(18),
                  ),
                  enabledBorder: OutlineInputBorder(
                    borderRadius: BorderRadius.circular(18),
                    borderSide: BorderSide(
                      color: Theme.of(context).colorScheme.primary.withAlpha(127),
                    ),
                  ),
                  focusedBorder: OutlineInputBorder(
                    borderRadius: BorderRadius.circular(18),
                    borderSide: sourceSwitcherBorderSide,
                  ),
                ),
                menuStyle: MenuStyle(
                  elevation: WidgetStateProperty.all(16),
                  shape: WidgetStateProperty.all<RoundedRectangleBorder>(
                    RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(18),
                      side: sourceSwitcherBorderSide,
                    ),
                  ),
                  // minimumSize: WidgetStateProperty.all(Size(200, 200)),
                  fixedSize: WidgetStateProperty.all(Size(200, 100)),
                ),
                textStyle: Theme.of(context).textTheme.bodyMedium,
                onSelected: (String? newValue) => downloadSource.value = newValue != null ? newValue : downloadSource.value,
                requestFocusOnTap: true,
                alignmentOffset: Offset(0, 10),
                dropdownMenuEntries: [
                  DropdownMenuEntry<String>(
                    value: 'GitHub',
                    label: 'GitHub',
                    leadingIcon: const Icon(CommunityMaterialIcons.github),
                  ),
                  DropdownMenuEntry<String>(
                    value: 'Crequency',
                    label: 'Crequency',
                    leadingIcon: const Icon(CommunityMaterialIcons.web),
                  ),
                ],
              ),
            ),
          ],
        ),
      ),
    );

    var recommendedChip = Chip(
      avatar: const Icon(Icons.recommend_rounded),
      label: Text('Public_Recommended'.tr),
    );

    return PageView(
      controller: pageController,
      physics: const NeverScrollableScrollPhysics(),
      scrollDirection: Axis.horizontal,
      children: [
        Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            InkWell(
              borderRadius: BorderRadius.all(Radius.elliptical(15, 15)),
              splashColor: context.iconColor?.withValues(alpha: 0.3),
              onTap: () {},
              child: const Image(
                width: heroIconSize,
                height: heroIconSize,
                alignment: Alignment.center,
                image: const AssetImage('assets/KitX-Icon-192x-margin-2x.png'),
                fit: BoxFit.fitWidth,
              ),
            ),
            const Column(
              children: [
                const Text('KitX', style: const TextStyle(fontSize: 46)),
                const Text('v3.23.04'),
              ],
            ),
            const SizedBox(height: 15),
            const Divider(),
            const SizedBox(height: 15),
            Expanded(
              child: ListView(
                shrinkWrap: true,
                children: [
                  StandardPlatformItem(
                    title: 'Windows',
                    subTitle: ('Download_Supported'.trParams({'content': 'Windows 10/11'}), null),
                    // ignore: dead_code
                    leading: const Icon(CommunityMaterialIcons.microsoft_windows, color: hideIconColor ? null : Colors.blue),
                    onTap: () => navigateTo(1),
                  ),
                  const SizedBox(height: tilesPadding),
                  StandardPlatformItem(
                    title: 'GNU/Linux',
                    subTitle: ('Download_Tested'.trParams({'content': 'Ubuntu 20.04+, Deepin ...'}), null),
                    // ignore: dead_code
                    leading: const Icon(CommunityMaterialIcons.linux, color: hideIconColor ? null : Colors.amberAccent),
                    onTap: () => navigateTo(2),
                  ),
                  const SizedBox(height: tilesPadding),
                  StandardPlatformItem(
                    title: 'MacOS',
                    subTitle: ('Download_Tested'.trParams({'content': 'MacOS Monterey'}), null),
                    // ignore: dead_code
                    leading: const Icon(CommunityMaterialIcons.apple, color: hideIconColor ? null : Colors.white70),
                    onTap: () => navigateTo(3),
                  ),
                  const SizedBox(height: tilesPadding),
                  StandardPlatformItem(
                    title: 'Android',
                    subTitle: (
                      'Download_Supported'.trParams({
                        'content': 'Android 5.0+',
                      }),
                      null
                    ),
                    // ignore: dead_code
                    leading: const Icon(CommunityMaterialIcons.android, color: hideIconColor ? null : Colors.greenAccent),
                    onTap: () => navigateTo(4),
                  ),
                  const SizedBox(height: tilesPadding),
                  StandardPlatformItem(
                    enabled: false,
                    title: 'iOS',
                    subTitle: ('Download_NoTest'.tr, null),
                    leading: const Icon(CommunityMaterialIcons.apple_ios),
                    onTap: () {},
                  ),
                  const SizedBox(height: tilesPadding),
                  Padding(
                    padding: EdgeInsets.only(right: 20),
                    child: Align(
                      alignment: Alignment.centerRight,
                      child: IconButton.outlined(
                        icon: const Icon(Icons.more_horiz_rounded),
                        onPressed: () {
                          showItemsDialog(
                            context,
                            [
                              ListTileItem(
                                title: 'Download_ElderVersions'.tr,
                                subTitle: ('Download_LookingForElderVersions'.tr, null),
                                leading: const Icon(CommunityMaterialIcons.view_list),
                                trailing: const Icon(CommunityMaterialIcons.open_in_new),
                                onTap: () {
                                  Get.back();
                                  openLink('GitHubRepo_KitX_Releases');
                                },
                              ),
                              const SizedBox(height: tilesPadding),
                              ListTileItem(
                                title: 'View_AboutPage'.tr,
                                subTitle: ('View_AboutPage_Tip'.tr, null),
                                leading: const Icon(Icons.info),
                                trailing: const Icon(CommunityMaterialIcons.open_in_new),
                                onTap: () {
                                  Get.back();
                                  Get.to(() => AboutPage());
                                },
                              ),
                            ],
                          );
                        },
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ],
        ),
        Obx(
          () {
            switch (index.value) {
              case 1:
                return WindowsPage(
                  tilesPadder: const SizedBox(height: tilesPadding),
                  downloadItemTilesPadder: const SizedBox(height: downloadItemTileBottomPadding),
                  recommendedChip: recommendedChip,
                  sourceSwitcher: sourceSwitcher,
                  runtimes: runtimes,
                );
              case 2:
                return LinuxPage(
                  tilesPadder: const SizedBox(height: tilesPadding),
                  downloadItemTilesPadder: const SizedBox(height: downloadItemTileBottomPadding),
                  recommendedChip: recommendedChip,
                  sourceSwitcher: sourceSwitcher,
                  runtimes: runtimes,
                );
              case 3:
                return MacOsPage(
                  tilesPadder: const SizedBox(height: tilesPadding),
                  downloadItemTilesPadder: const SizedBox(height: downloadItemTileBottomPadding),
                  recommendedChip: recommendedChip,
                  sourceSwitcher: sourceSwitcher,
                  runtimes: runtimes,
                );
              case 4:
                return AndroidPage(
                  tilesPadder: const SizedBox(height: tilesPadding),
                  downloadItemTilesPadder: const SizedBox(height: downloadItemTileBottomPadding),
                  recommendedChip: recommendedChip,
                  sourceSwitcher: sourceSwitcher,
                  runtimes: runtimes,
                );
              case 5:
                return IosPage(
                  tilesPadder: const SizedBox(height: tilesPadding),
                  downloadItemTilesPadder: const SizedBox(height: downloadItemTileBottomPadding),
                  recommendedChip: recommendedChip,
                  sourceSwitcher: sourceSwitcher,
                  runtimes: runtimes,
                );
            }

            return DownloadItemsBlock(children: []);
          },
        ),
      ],
    );
  }
}
