// 由 kitx-standard 生成，勿手改。
// standard: 1.0.0-draft.1
// source: samples/contracts/*.contract.json (aggregate)

export 'kitx_example_greet_v1.g.dart';
export 'kitx_image_resize_v1.g.dart';

final class KitxGeneratedContractInfo {
  final String capability;
  final int major;
  final String digest;
  final String source;
  final String requestType;
  final String responseType;
  const KitxGeneratedContractInfo({
    required this.capability,
    required this.major,
    required this.digest,
    required this.source,
    required this.requestType,
    required this.responseType,
  });
}

const List<KitxGeneratedContractInfo> kitxGeneratedContracts = <KitxGeneratedContractInfo>[
  KitxGeneratedContractInfo(capability: 'kitx.example.greet', major: 1, digest: 'sha256:9ce5af44123010a52228c7ec0d94ec74e918ebaea501be4a930d8eec2cce8f81', source: 'samples/contracts/kitx.example.greet@1.contract.json', requestType: 'GreetRequest', responseType: 'GreetResponse'),
  KitxGeneratedContractInfo(capability: 'kitx.image.resize', major: 1, digest: 'sha256:0cb4ee54a5c2d3ef3131fcce270183b2da4eeaee74536c315ffe4f00c6f2bc19', source: 'samples/contracts/kitx.image.resize@1.contract.json', requestType: 'ResizeRequest', responseType: 'ResizeResponse'),
];
