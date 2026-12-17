import 'package:community_material_icon/community_material_icon.dart';
import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:kitx_website/pages/controls/download_items_block.dart';
import 'package:kitx_website/pages/controls/download_list.dart';
import 'package:kitx_website/pages/controls/download_pages/download_controls/download_version_chip.dart';
import 'package:kitx_website/pages/controls/list_tile_item.dart';
import 'package:kitx_website/pages/controls/standard_download_item.dart';
import 'package:kitx_website/pages/controls/styles/tile_radius.dart';

class MacOsPage extends StatelessWidget {
  final SizedBox tilesPadder;
  final SizedBox downloadItemTilesPadder;
  final Widget recommendedChip;
  final Widget sourceSwitcher;
  final List<String> runtimes;

  const MacOsPage({
    super.key,
    required this.tilesPadder,
    required this.downloadItemTilesPadder,
    required this.recommendedChip,
    required this.sourceSwitcher,
    required this.runtimes,
  });

  @override
  Widget build(BuildContext context) {
    return DownloadItemsBlock(
      trailing: ElevatedButton.icon(
        onPressed: null,
        icon: const Icon(CommunityMaterialIcons.apple, color: Colors.white),
        label: Padding(
          padding: EdgeInsets.symmetric(horizontal: 5, vertical: 10),
          child: Text('MacOS', style: TextStyle(color: Colors.white)),
        ),
        style: ButtonStyle(
          backgroundColor: WidgetStatePropertyAll(Colors.black87),
          shape: WidgetStatePropertyAll(
            RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(10),
              side: BorderSide(color: Colors.black87),
            ),
          ),
        ),
      ),
      children: [
        tilesPadder,
        DownloadVersionChip(label: 'Download_Installer'.tr),
        tilesPadder,
        ListTileItem(
          enabled: true,
          title: 'To be continued ...',
          subTitle: (null, null),
          shape: tileRadiusListTile,
          leading: null,
          trailing: const Icon(Icons.schedule),
          onTap: () {},
        ),
        tilesPadder,
        DownloadVersionChip(label: 'Download_Portable'.tr),
        tilesPadder,
        StandardDownloadItem(
          title: 'Download_ApplyTo'.trParams({
            'content': 'MacOS ${'Bits_64'.tr} (${'CPU_Apple'.tr})',
          }),
          subTitle: (
            null,
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('osx-arm64-single.pubxml'),
                tilesPadder,
                Wrap(
                  spacing: 10,
                  runSpacing: 10,
                  children: [
                    Chip(label: Text('Bits_64'.tr)),
                    Chip(label: Text('CPU_Apple'.tr)),
                    Chip(label: Text('With_Runtime'.trArgs(runtimes))),
                  ],
                ),
                downloadItemTilesPadder,
              ],
            )
          ),
          onTap: () => beginDownload(context, 'osx-arm64-single.pubxml'),
        ),
        tilesPadder,
        StandardDownloadItem(
          title: 'Download_ApplyTo'.trParams({
            'content': 'MacOS ${'Bits_64'.tr} (${'CPU_Intel'.tr})',
          }),
          subTitle: (
            null,
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('osx-x64-single.pubxml'),
                tilesPadder,
                Wrap(
                  spacing: 10,
                  runSpacing: 10,
                  children: [
                    Chip(label: Text('Bits_64'.tr)),
                    Chip(label: Text('CPU_Intel'.tr)),
                    Chip(label: Text('With_Runtime'.trArgs(runtimes))),
                  ],
                ),
                downloadItemTilesPadder,
              ],
            )
          ),
          onTap: () => beginDownload(context, 'osx-x64-single.pubxml'),
        ),
        sourceSwitcher,
      ],
    );
  }
}
