@TestOn('browser')
library;

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:kitx_website/main.dart';
import 'package:kitx_website/pages/navigation_page.dart';
import 'package:kitx_website/utils/global.dart';

// The app imports web-only libraries (dart:js_interop / package:web), so this
// smoke test must run in a browser: `flutter test --platform chrome`.
void main() {
  testWidgets('MainApp renders the navigation shell', (WidgetTester tester) async {
    await tester.pumpWidget(MainApp());
    await tester.pump();

    expect(find.byType(MainApp), findsOneWidget);
    expect(find.byType(NavigationPage), findsOneWidget);
    expect(find.byType(Scaffold), findsWidgets);
    expect(find.text('KitX Website'), findsOneWidget);
  });

  testWidgets('milestones navigation destination changes the page index', (WidgetTester tester) async {
    await tester.pumpWidget(MainApp());
    await tester.pump();

    await tester.tap(find.byIcon(Icons.timeline));
    await tester.pump();
    await tester.pump(const Duration(seconds: 1));

    expect(app.navigationIndex.value, 2);
  });
}
