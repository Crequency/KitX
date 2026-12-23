import 'package:flutter/material.dart';
import 'package:kitx_website/pages/controls/list_tile_item.dart';
import 'package:kitx_website/pages/controls/styles/tile_radius.dart';

class StandardDownloadItem extends StatelessWidget {
  final bool enabled;
  final String title;
  final (String?, Widget?) subTitle;
  final Widget? leading;
  final Widget? trailing;
  final VoidCallback? onTap;
  final bool showBadge;
  final Widget? badgeLabel;
  final Offset? badgeOffset;

  const StandardDownloadItem({
    Key? key,
    this.enabled = true,
    this.title = '',
    required this.subTitle,
    this.leading,
    this.trailing,
    this.onTap,
    this.showBadge = false,
    this.badgeLabel,
    this.badgeOffset,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    final content = ListTileItem(
      enabled: enabled,
      title: title,
      subTitle: subTitle,
      shape: tileRadiusListTile,
      leading: leading,
      trailing: trailing ?? const Icon(Icons.download),
      onTap: onTap,
    );

    return showBadge
        ? Badge(
            child: content,
            label: badgeLabel,
            offset: badgeOffset,
          )
        : content;
  }
}
