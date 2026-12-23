import 'package:flutter/material.dart';
import 'package:kitx_website/pages/controls/list_tile_item.dart';
import 'package:kitx_website/pages/controls/styles/tile_radius.dart';

class StandardPlatformItem extends StatelessWidget {
  final bool enabled;
  final String title;
  final (String?, Widget?) subTitle;
  final Widget? leading;
  final VoidCallback? onTap;

  const StandardPlatformItem({
    Key? key,
    this.enabled = true,
    this.title = '',
    required this.subTitle,
    this.leading,
    this.onTap,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return ListTileItem(
      enabled: enabled,
      title: title,
      subTitle: subTitle,
      shape: tileRadiusListTile,
      leading: leading,
      trailing: const Icon(Icons.keyboard_arrow_right),
      onTap: onTap,
    );
  }
}
