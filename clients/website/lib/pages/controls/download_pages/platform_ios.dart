import 'package:community_material_icon/community_material_icon.dart';
import 'package:flutter/material.dart';
import 'package:kitx_website/pages/controls/download_items_block.dart';

class IosPage extends StatelessWidget {
  final SizedBox tilesPadder;
  final SizedBox downloadItemTilesPadder;
  final Widget recommendedChip;
  final Widget sourceSwitcher;
  final List<String> runtimes;

  const IosPage({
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
      trailing: Padding(
        padding: EdgeInsets.only(right: 5),
        child: const Icon(CommunityMaterialIcons.apple_ios),
      ),
      children: [
        sourceSwitcher,
      ],
    );
  }
}
