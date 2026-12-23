// KitX Standard · Dart SDK
// spec/02 §9 与 spec/03 §8 的硬上限。

class KitxLimits {
  static const int frameBytes = 4 * 1024 * 1024;
  static const int depth = 32;
  static const int recordFields = 256;
  static const int listItems = 4096;
  static const int mapEntries = 1024;
  static const int stringScalars = 1024 * 1024;
  static const int bytesDecoded = 2 * 1024 * 1024;
  static const int extBytes = 64 * 1024;
  static const int resourceRefJsonBytes = 4 * 1024;
}
