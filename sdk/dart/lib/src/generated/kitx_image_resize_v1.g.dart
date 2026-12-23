// 由 kitx-standard 生成，勿手改。
// standard: 1.0.0-draft.1
// source: samples/contracts/kitx.image.resize@1.contract.json @ sha256:0cb4ee54a5c2d3ef3131fcce270183b2da4eeaee74536c315ffe4f00c6f2bc19

T _reqCast<T>(Object? value, String path) {
  if (value is! T) throw FormatException('invalid ' + path + ': expected ' + T.toString());
  return value;
}

final class ResizeSize {
  final int width;
  final int height;

  const ResizeSize({required this.width, required this.height});

  factory ResizeSize.fromJson(Map<String, Object?> json) {
    final Object? widthRaw = json['width'];
    final int width = _reqCast<int>(widthRaw, 'ResizeSize.width');
    final Object? heightRaw = json['height'];
    final int height = _reqCast<int>(heightRaw, 'ResizeSize.height');
    return ResizeSize(width: width, height: height);
  }

  Map<String, Object?> toJson() => <String, Object?>{
    'width': width,
    'height': height,
  };
}


final class ResizeRequest {
  final Map<String, Object?> image;
  final ResizeSize size;
  final String? format;

  const ResizeRequest({required this.image, required this.size, this.format});

  factory ResizeRequest.fromJson(Map<String, Object?> json) {
    final Object? imageRaw = json['image'];
    final Map<String, Object?> image = Map<String, Object?>.from(_reqCast<Map>(imageRaw, 'ResizeRequest.image'));
    final Object? sizeRaw = json['size'];
    final ResizeSize size = ResizeSize.fromJson(Map<String, Object?>.from(_reqCast<Map>(sizeRaw, 'ResizeRequest.size')));
    final Object? formatRaw = json['format'];
    final String? format = formatRaw == null ? null : _reqCast<String>(formatRaw, 'ResizeRequest.format');
    return ResizeRequest(image: image, size: size, format: format);
  }

  Map<String, Object?> toJson() => <String, Object?>{
    'image': image,
    'size': size.toJson(),
    if (format != null) 'format': format,
  };
}


final class ResizeResponse {
  final Map<String, Object?> image;
  final ResizeSize size;

  const ResizeResponse({required this.image, required this.size});

  factory ResizeResponse.fromJson(Map<String, Object?> json) {
    final Object? imageRaw = json['image'];
    final Map<String, Object?> image = Map<String, Object?>.from(_reqCast<Map>(imageRaw, 'ResizeResponse.image'));
    final Object? sizeRaw = json['size'];
    final ResizeSize size = ResizeSize.fromJson(Map<String, Object?>.from(_reqCast<Map>(sizeRaw, 'ResizeResponse.size')));
    return ResizeResponse(image: image, size: size);
  }

  Map<String, Object?> toJson() => <String, Object?>{
    'image': image,
    'size': size.toJson(),
  };
}
