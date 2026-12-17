import 'package:flutter/material.dart';
import 'package:kitx_website/pages/controls/general/sized_loading.dart';

class FdroidIconButton extends StatelessWidget {
  final double size;

  final bool wrapInkWell;
  final bool wrapChip;

  const FdroidIconButton({Key? key, this.size = 30, this.wrapInkWell = false, this.wrapChip = false}) : super(key: key);

  @override
  Widget build(BuildContext context) {
    var loading = SizedLoading(size: size);

    var image = Padding(
      padding: EdgeInsets.all(2),
      child: Image.asset(
        'assets/ThirdParty/fdroid-logo.png',
        width: size,
        height: size,
        alignment: Alignment.center,
        fit: BoxFit.fitWidth,
        // Show a loading indicator while the image is loading
        frameBuilder: (BuildContext context, Widget child, int? frame, bool wasSynchronouslyLoaded) {
          return wasSynchronouslyLoaded || frame != null ? child : loading;
        },
      ),
    );

    if (wrapInkWell) {
      return InkWell(
        radius: 25,
        onTap: () {},
        child: image,
      );
    } else if (wrapChip) {
      return Chip(label: image);
    } else {
      return image;
    }
  }
}
