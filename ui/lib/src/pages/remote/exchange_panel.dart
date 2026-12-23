import 'dart:async';
import 'dart:io';

import 'package:file_selector/file_selector.dart';
import 'package:flutter/material.dart';
import 'package:path_provider/path_provider.dart';
import 'package:share_plus/share_plus.dart';

import '../../common/l10n_extension.dart';
import '../../ffi/android_documents.dart';
import '../../state/exchange_store.dart';
import '../../theme/app_icons.dart';
import '../../theme/app_theme.dart';
import '../../theme/metrics.dart';
import 'exchange_ssh.dart';

/// Files and messages of one share in a single conversation, with its
/// clipboard and SSH in the title. [name] is the other device's; none for
/// this device's own share.
Future<void> showExchange(
  BuildContext context,
  ExchangeStore store, {
  String? name,
}) async {
  if (store.open) return;
  unawaited(store.enter());
  try {
    await showDialog<void>(
      context: context,
      builder: (_) => _Panel(store, name ?? store.computerName),
    );
  } finally {
    store.leave();
  }
}

/// Something of the exchange wants its owner: an item came in, or a file
/// is on its way. Nothing shows while it only runs.
class ExchangeIndicator extends StatelessWidget {
  const ExchangeIndicator({super.key, required this.store, required this.open});
  final ExchangeStore store;
  final VoidCallback? open;
  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: store,
    builder: (context, _) {
      if (!store.active ||
          store.open ||
          (store.unread == 0 && !store.transferring)) {
        return const SizedBox.shrink();
      }
      return Badge.count(
        count: store.unread,
        isLabelVisible: store.unread > 0,
        child: IconButton.filledTonal(
          onPressed: open,
          tooltip: store.transferName ?? context.l10n.exchangeTitle,
          icon: store.transferring
              ? SizedBox.square(
                  dimension: 18,
                  child: CircularProgressIndicator(
                    value: store.progress,
                    strokeWidth: 2,
                  ),
                )
              : const Icon(AppIcons.exchange, size: 18),
        ),
      );
    },
  );
}

class _Panel extends StatefulWidget {
  const _Panel(this.store, this.name);
  final ExchangeStore store;
  final String? name;
  @override
  State<_Panel> createState() => _PanelState();
}

class _PanelState extends State<_Panel> {
  final _message = TextEditingController();
  ExchangeStore get s => widget.store;
  bool get mobile => Platform.isAndroid || Platform.isIOS;

  @override
  void dispose() {
    _message.dispose();
    super.dispose();
  }

  VoidCallback? task(Future<void> Function() action) =>
      s.busy ? null : () => unawaited(s.run(action));

  VoidCallback? fileTask(Future<void> Function() action) =>
      s.choosingFile ? null : () => unawaited(s.run(action, file: true));

  Future<void> _upload() async {
    final session = s.session;
    if (Platform.isAndroid) {
      await for (final file in AndroidDocuments.pick()) {
        if (!mounted || session != s.session) break;
        if (!await s.transfer(path: file.path, displayName: file.name)) break;
        if (!mounted || session != s.session) break;
      }
      return;
    }
    final selection = await openFiles();
    for (final file in selection) {
      if (!mounted || session != s.session) break;
      if (!await s.transfer(path: file.path, displayName: file.name)) break;
    }
  }

  Future<void> _save(SharedEntry file, {bool share = false}) async {
    final session = s.session;
    final id = file['id'] as String;
    final name = file['name'] as String;
    Directory? scratch;
    try {
      String? path;
      if (mobile) {
        // Share sheets infer the name and type from the file path. Use
        // only a single leaf inside an exclusive, temporary directory.
        if (name.isEmpty ||
            name == '.' ||
            name == '..' ||
            name.contains('/') ||
            name.contains('\\')) {
          throw StateError(context.l10n.exchangePickAnother);
        }
        scratch = await (await getTemporaryDirectory()).createTemp(
          'pb-receive-',
        );
        path = '${scratch.path}/$name';
      } else {
        path = (await getSaveLocation(
          suggestedName: name,
          confirmButtonText: context.l10n.save,
        ))?.path;
      }
      if (!mounted || path == null || session != s.session) return;
      if (await File(path).exists()) {
        if (mounted) throw StateError(context.l10n.exchangePickAnother);
        return;
      }
      if (!mounted || session != s.session) return;
      final saved = await s.transfer(path: path, displayName: name, id: id);
      if (saved && mounted && mobile && session == s.session) {
        if (Platform.isAndroid && !share) {
          await AndroidDocuments.save(path);
          return;
        }
        final box = context.findRenderObject() as RenderBox?;
        await SharePlus.instance.share(
          ShareParams(
            files: [XFile(path)],
            sharePositionOrigin: box == null
                ? null
                : box.localToGlobal(Offset.zero) & box.size,
          ),
        );
      }
    } finally {
      if (scratch != null) {
        try {
          await scratch.delete(recursive: true);
        } on FileSystemException {
          // The operating system can evict these temporary files first.
        }
      }
    }
  }

  String _sender(SharedEntry item) => switch (item['sender']) {
    'host' => context.l10n.exchangeHost,
    'agent' => context.l10n.exchangeAgent,
    _ => context.l10n.exchangeViewer,
  };

  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: s,
    builder: (context, _) {
      // Dialog applies the IME insets before laying out its child. Keep the
      // host clear of the screen-sharing controls above the navigator.
      final keyboard = MediaQuery.viewInsetsOf(context).bottom > 0;
      return Dialog(
        // The platform animates the insets. A second animation would keep
        // the old height for a frame after the keyboard has disappeared.
        insetAnimationDuration: Duration.zero,
        insetPadding: EdgeInsets.fromLTRB(
          14,
          s.host ? kToolbarHeight : 18,
          14,
          keyboard ? 4 : 18,
        ),
        child: SizedBox(
          width: 520,
          height: 600,
          child: LayoutBuilder(
            builder: (context, space) =>
                _contents(context, space.maxHeight, keyboard),
          ),
        ),
      );
    },
  );

  Widget _contents(BuildContext context, double height, bool keyboard) {
    final l = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    // Typing on a short screen: the conversation and its field take all of
    // it, and the field gets a way to put the keyboard away.
    final line = MediaQuery.textScalerOf(context).scale(18);
    final composing = s.active && keyboard && height < 300 + 4 * line;
    return Padding(
      padding: composing
          ? const EdgeInsets.symmetric(horizontal: 10, vertical: 4)
          : const EdgeInsets.fromLTRB(18, 10, 12, 14),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (!composing) _header(context),
          if (s.error case final error? when !composing)
            Padding(
              padding: const EdgeInsets.only(bottom: 6),
              child: Tooltip(
                message: error,
                child: Text(
                  error,
                  style: TextStyle(fontSize: 12.5, color: scheme.error),
                  maxLines: 2,
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ),
          if (s.busy || s.choosingFile && !s.transferring)
            const LinearProgressIndicator(minHeight: 2),
          if (!s.active)
            Expanded(
              child: _Empty(
                text: l.exchangeOff,
                action: l.retry,
                onPressed: task(() => s.refresh(initial: true)),
              ),
            )
          else ...[
            // Keep the focused field mounted when the header disappears.
            Expanded(key: ValueKey(s.session), child: _timeline(context)),
            if (s.transferring && !composing) _transfer(context),
            _composer(context, composing: composing),
          ],
        ],
      ),
    );
  }

  Widget _header(BuildContext context) {
    final l = context.l10n;
    return Padding(
      padding: const EdgeInsets.only(bottom: 8),
      child: Row(
        children: [
          Expanded(
            child: Text(
              widget.name ?? l.exchangeTitle,
              style: const TextStyle(fontSize: 17, fontWeight: FontWeight.w600),
              maxLines: 1,
              overflow: TextOverflow.ellipsis,
            ),
          ),
          if (s.active) ...[
            _Clipboard(store: s, task: task),
            if (s.ssh && (!mobile || !s.host))
              IconButton(
                key: const Key('exchange-ssh'),
                tooltip: 'SSH',
                onPressed: () => unawaited(
                  s.host
                      ? showHostSsh(context, s)
                      : showSsh(context, s, widget.name ?? ''),
                ),
                icon: const Icon(AppIcons.key, size: AppIconSize.button),
              ),
            if (s.host || s.computerName != null)
              IconButton(
                key: const Key('exchange-stop'),
                tooltip: s.host ? l.exchangeStop : l.viewerDisconnect,
                onPressed: () {
                  if (s.host) {
                    unawaited(s.prefs?.set(files: false));
                  } else {
                    s.reset();
                  }
                  Navigator.pop(context);
                },
                icon: const Icon(AppIcons.disconnect, size: AppIconSize.button),
              ),
          ],
          IconButton(
            onPressed: () => Navigator.pop(context),
            tooltip: l.close,
            icon: const Icon(AppIcons.close, size: AppIconSize.button),
          ),
        ],
      ),
    );
  }

  Widget _transfer(BuildContext context) => Padding(
    padding: const EdgeInsets.only(bottom: 4),
    child: Row(
      children: [
        Expanded(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            mainAxisSize: MainAxisSize.min,
            children: [
              Text(
                s.transferName ?? '',
                maxLines: 1,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(fontSize: 12.5),
              ),
              const SizedBox(height: 4),
              LinearProgressIndicator(value: s.progress),
            ],
          ),
        ),
        TextButton(onPressed: s.cancel, child: Text(context.l10n.cancel)),
      ],
    ),
  );

  Widget _composer(BuildContext context, {required bool composing}) {
    final l = context.l10n;
    final send = task(() async {
      final text = _message.text;
      await s.message(text);
      if (mounted && text == _message.text) _message.clear();
    });
    return Row(
      children: [
        if (composing)
          IconButton(
            onPressed: () => FocusScope.of(context).unfocus(),
            tooltip: [l.touchHideKeyboard, ?s.error].join(' · '),
            icon: Badge(
              isLabelVisible: s.error != null,
              child: const Icon(AppIcons.chevronDown),
            ),
          ),
        IconButton(
          key: const Key('exchange-attach'),
          onPressed: fileTask(_upload),
          icon: composing && s.transferring
              ? SizedBox.square(
                  dimension: 20,
                  child: CircularProgressIndicator(
                    value: s.progress,
                    strokeWidth: 2,
                  ),
                )
              : const Icon(AppIcons.attach),
          tooltip: l.exchangeUpload,
        ),
        Expanded(
          child: TextField(
            key: const Key('exchange-message'),
            controller: _message,
            textAlignVertical: TextAlignVertical.center,
            textInputAction: TextInputAction.send,
            onSubmitted: (_) => send?.call(),
            decoration: InputDecoration(
              hintText: l.exchangeMessageHint,
              isDense: true,
              contentPadding: const EdgeInsets.symmetric(
                horizontal: 14,
                vertical: 11,
              ),
            ),
          ),
        ),
        IconButton(
          key: const Key('exchange-send'),
          onPressed: send,
          tooltip: l.exchangeSend,
          icon: const Icon(AppIcons.send),
        ),
      ],
    );
  }

  Widget _timeline(BuildContext context) {
    final entries = s.timeline;
    if (entries.isEmpty) {
      final l = context.l10n;
      return _Empty(
        text: [
          l.exchangeEmpty,
          // Android reads a copy only in front, or when asked to.
          if (s.android != null)
            s.host ? l.exchangeAndroidHost : l.exchangeAndroidSend,
        ].join('\n\n'),
      );
    }
    return ListView.builder(
      reverse: true,
      padding: const EdgeInsets.fromLTRB(0, 8, 6, 8),
      keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
      itemCount: entries.length,
      itemBuilder: (context, i) =>
          _entry(context, entries[entries.length - 1 - i]),
    );
  }

  Widget _entry(BuildContext context, SharedEntry entry) {
    final scheme = Theme.of(context).colorScheme;
    final outgoing = (entry['sender'] == 'host') == s.host;
    final text = entry['text'] as String?;
    return Align(
      alignment: outgoing
          ? AlignmentDirectional.centerEnd
          : AlignmentDirectional.centerStart,
      child: Container(
        constraints: const BoxConstraints(maxWidth: 380),
        margin: const EdgeInsets.symmetric(vertical: 4),
        padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 9),
        decoration: BoxDecoration(
          color: outgoing ? scheme.tertiaryContainer : cardFieldFill(scheme),
          borderRadius: BorderRadius.circular(kRowRadius),
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            // One's own side needs no name.
            if (!outgoing)
              Padding(
                padding: const EdgeInsets.only(bottom: 2),
                child: Text(
                  _sender(entry),
                  style: TextStyle(fontSize: 11.5, color: quietText(scheme)),
                ),
              ),
            if (text != null) SelectableText(text) else _file(context, entry),
          ],
        ),
      ),
    );
  }

  Widget _file(BuildContext context, SharedEntry file) {
    final l = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    Widget action(IconData icon, String label, {bool share = false}) =>
        IconButton(
          tooltip: label,
          visualDensity: VisualDensity.compact,
          onPressed: fileTask(() => _save(file, share: share)),
          icon: Icon(icon, size: AppIconSize.button),
        );
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Icon(AppIcons.attach, size: AppIconSize.button, color: scheme.primary),
        const SizedBox(width: 10),
        Flexible(
          child: Column(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Text(
                file['name'] as String,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: const TextStyle(fontWeight: FontWeight.w500),
              ),
              Text(
                _size(file['size'] as int),
                style: TextStyle(fontSize: 12, color: quietText(scheme)),
              ),
            ],
          ),
        ),
        const SizedBox(width: 6),
        if (!Platform.isIOS) action(AppIcons.download, l.save),
        if (mobile)
          action(
            AppIcons.share,
            Platform.isAndroid ? l.exchangeShareFile : l.exchangeOpenFiles,
            share: true,
          ),
      ],
    );
  }

  String _size(int size) {
    if (size < 1024) return '$size B';
    if (size < 1024 * 1024) return '${(size / 1024).toStringAsFixed(1)} KiB';
    return '${(size / 1024 / 1024).toStringAsFixed(1)} MiB';
  }
}

/// Nothing here yet, and what to do about it.
class _Empty extends StatelessWidget {
  const _Empty({required this.text, this.action, this.onPressed});

  final String text;
  final String? action;
  final VoidCallback? onPressed;

  @override
  Widget build(BuildContext context) => Center(
    child: SingleChildScrollView(
      padding: const EdgeInsets.symmetric(horizontal: 32),
      child: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          Text(
            text,
            textAlign: TextAlign.center,
            style: TextStyle(
              fontSize: 13,
              height: 1.5,
              color: quietText(Theme.of(context).colorScheme),
            ),
          ),
          if (action case final action?) ...[
            const SizedBox(height: 12),
            FilledButton.tonal(onPressed: onPressed, child: Text(action)),
          ],
        ],
      ),
    ),
  );
}

/// The clipboard, one button: lit while it follows, with a menu to turn
/// that on and off and to send or take one copy by hand.
class _Clipboard extends StatelessWidget {
  const _Clipboard({required this.store, required this.task});

  final ExchangeStore store;
  final VoidCallback? Function(Future<void> Function()) task;

  @override
  Widget build(BuildContext context) {
    final l = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    final s = store;
    final shared = s.clipboard != null;
    Widget item(IconData? icon, String label, Future<void> Function()? run) =>
        MenuItemButton(
          leadingIcon: Icon(icon, size: AppIconSize.inline),
          onPressed: run == null ? null : task(run),
          child: Text(label),
        );
    return MenuAnchor(
      menuChildren: [
        item(
          s.automatic ? AppIcons.check : null,
          l.exchangeAuto,
          () => s.setClipboard(!s.automatic),
        ),
        const Divider(height: 9),
        item(AppIcons.send, l.exchangeSendClipboard, s.sendClipboard),
        item(
          AppIcons.copy,
          l.exchangeCopyClipboard,
          shared ? s.copyClipboard : null,
        ),
        item(AppIcons.clear, l.exchangeClear, shared ? s.clearClipboard : null),
        if (s.android case final phone? when s.automatic)
          item(AppIcons.add, l.exchangeAddTile, phone.addTile),
      ],
      builder: (context, menu, _) => IconButton(
        key: const Key('exchange-clipboard'),
        tooltip: s.automatic ? l.exchangeAutoOn : l.exchangeAutoOff,
        isSelected: s.automatic,
        style: s.automatic
            ? IconButton.styleFrom(
                backgroundColor: scheme.tertiaryContainer,
                foregroundColor: signalColor(scheme),
              )
            : null,
        onPressed: () => menu.isOpen ? menu.close() : menu.open(),
        icon: const Icon(AppIcons.clipboard, size: AppIconSize.button),
      ),
    );
  }
}
