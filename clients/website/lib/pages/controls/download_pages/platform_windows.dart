import 'package:community_material_icon/community_material_icon.dart';
import 'package:flutter/material.dart';
import 'package:get/get.dart';
import 'package:kitx_website/pages/controls/download_items_block.dart';
import 'package:kitx_website/pages/controls/download_list.dart';
import 'package:kitx_website/pages/controls/download_pages/download_controls/download_version_chip.dart';
import 'package:kitx_website/pages/controls/list_tile_item.dart';
import 'package:kitx_website/pages/controls/standard_download_item.dart';
import 'package:kitx_website/pages/controls/styles/tile_radius.dart';

class WindowsPage extends StatelessWidget {
  final SizedBox tilesPadder;
  final SizedBox downloadItemTilesPadder;
  final Widget recommendedChip;
  final Widget sourceSwitcher;
  final List<String> runtimes;

  const WindowsPage({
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
        icon: const Icon(CommunityMaterialIcons.microsoft_windows, color: Colors.white),
        label: Padding(
          padding: EdgeInsets.symmetric(horizontal: 5, vertical: 10),
          child: Text('Windows', style: TextStyle(color: Colors.white)),
        ),
        style: ButtonStyle(
          backgroundColor: WidgetStatePropertyAll(Colors.blue),
          shape: WidgetStatePropertyAll(
            RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(10),
              side: BorderSide(color: Colors.blue),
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
            'content': 'Windows ${'Bits_64'.tr}',
          }),
          subTitle: (
            null,
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('win-x64-single.pubxml'),
                tilesPadder,
                Wrap(
                  spacing: 10,
                  runSpacing: 10,
                  children: [
                    recommendedChip,
                    Chip(label: Text('Bits_64'.tr)),
                    Chip(label: Text('With_Runtime'.trArgs(runtimes))),
                  ],
                ),
                downloadItemTilesPadder,
              ],
            )
          ),
          onTap: () => beginDownload(context, 'win-x64-single.pubxml'),
        ),
        tilesPadder,
        StandardDownloadItem(
          title: 'Download_ApplyTo'.trParams({
            'content': 'Windows ${'Bits_32'.tr}',
          }),
          subTitle: (
            null,
            Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text('win-x86-single.pubxml'),
                tilesPadder,
                Wrap(
                  spacing: 10,
                  runSpacing: 10,
                  children: [
                    Chip(label: Text('Bits_32'.tr)),
                    Chip(label: Text('With_Runtime'.trArgs(runtimes))),
                  ],
                ),
                downloadItemTilesPadder,
              ],
            )
          ),
          onTap: () => beginDownload(context, 'win-x86-single.pubxml'),
        ),
        sourceSwitcher,
      ],
    );
  }
}
