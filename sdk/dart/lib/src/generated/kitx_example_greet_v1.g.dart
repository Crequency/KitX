// 由 kitx-standard 生成，勿手改。
// standard: 1.0.0-draft.1
// source: samples/contracts/kitx.example.greet@1.contract.json @ sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81

T _reqCast<T>(Object? value, String path) {
  if (value is! T) throw FormatException('invalid ' + path + ': expected ' + T.toString());
  return value;
}

final class GreetRequest {
  final String name;

  const GreetRequest({required this.name});

  factory GreetRequest.fromJson(Map<String, Object?> json) {
    final Object? nameRaw = json['name'];
    final String name = _reqCast<String>(nameRaw, 'GreetRequest.name');
    return GreetRequest(name: name);
  }

  Map<String, Object?> toJson() => <String, Object?>{
    'name': name,
  };
}


final class GreetResponse {
  final String message;

  const GreetResponse({required this.message});

  factory GreetResponse.fromJson(Map<String, Object?> json) {
    final Object? messageRaw = json['message'];
    final String message = _reqCast<String>(messageRaw, 'GreetResponse.message');
    return GreetResponse(message: message);
  }

  Map<String, Object?> toJson() => <String, Object?>{
    'message': message,
  };
}
