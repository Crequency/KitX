import 'package:flutter/material.dart';

class SizedLoading extends StatelessWidget {
  final double size;
  final EdgeInsets padding;

  const SizedLoading({
    Key? key,
    required this.size,
    this.padding = const EdgeInsets.all(4),
  }) : super(key: key);

  @override
  Widget build(BuildContext context) {
    return SizedBox(
      width: size,
      height: size,
      child: Center(
        child: Padding(
          padding: padding,
          child: const CircularProgressIndicator(strokeWidth: 2),
        ),
      ),
    );
  }
}
