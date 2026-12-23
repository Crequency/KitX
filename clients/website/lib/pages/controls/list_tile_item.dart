import 'package:flutter/material.dart';

class ListTileItem extends StatelessWidget {
  final bool enabled;
  final String title;
  final (String?, Widget?) subTitle;
  final ShapeBorder? shape;
  final Widget? leading;
  final Widget? trailing;
  final VoidCallback? onTap;

  const ListTileItem({
    Key? key,
    this.enabled = true,
    required this.title,
    required this.subTitle,
    this.shape,
    this.leading,
    this.trailing,
    this.onTap,
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return ListTile(
      enabled: enabled,
      title: Text(title),
      subtitle: subTitle.$1 == null ? subTitle.$2 : Text(subTitle.$1!),
      shape: shape,
      leading: leading,
      trailing: trailing,
      onTap: onTap,
    );
  }
}
