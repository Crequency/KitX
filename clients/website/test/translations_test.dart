import 'package:flutter_test/flutter_test.dart';
import 'package:kitx_website/utils/translation/en_us.dart';
import 'package:kitx_website/utils/translation/zh_cn.dart';

void main() {
  test('English and Simplified Chinese translations expose the same keys', () {
    expect(en_US.keys.toSet(), equals(zh_CN.keys.toSet()));
    expect(en_US.values.where((value) => value.isEmpty), isEmpty);
    expect(zh_CN.values.where((value) => value.isEmpty), isEmpty);
  });
}
