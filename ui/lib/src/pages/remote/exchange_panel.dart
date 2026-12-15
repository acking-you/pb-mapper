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
import 'exchange_ssh.dart';

Future<void> showExchange(
  BuildContext context,
  ExchangeStore store, {
  bool ssh = false,
}) async {
  if (store.open) return;
  unawaited(store.enter());
  try {
    await showDialog<void>(
      context: context,
      builder: (_) => _Panel(store, ssh),
    );
  } finally {
    store.leave();
  }
}

/// Keep active clipboard synchronization and incoming items visible
/// even while the viewer is in full screen.
class ExchangeIndicator extends StatelessWidget {
  const ExchangeIndicator({super.key, required this.store, required this.open});
  final ExchangeStore store;
  final VoidCallback? open;
  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: store,
    builder: (context, _) {
      if (!store.active || store.open) return const SizedBox.shrink();
      if (!store.host &&
          store.computerName == null &&
          !store.automatic &&
          !store.transferring &&
          store.unread == 0 &&
          store.error == null) {
        return const SizedBox.shrink();
      }
      final scheme = Theme.of(context).colorScheme;
      final l = context.l10n;
      final label = [
        if (store.host) l.exchangeHost,
        ?store.computerName,
        store.automatic ? l.exchangeAutoOn : l.exchangeTitle,
      ].join(' · ');
      return Badge.count(
        count: store.unread,
        isLabelVisible: store.unread > 0,
        child: IconButton.filledTonal(
          onPressed: open,
          tooltip: store.error ?? store.transferName ?? label,
          icon: store.transferring
              ? SizedBox.square(
                  dimension: 18,
                  child: CircularProgressIndicator(
                    value: store.progress,
                    strokeWidth: 2,
                  ),
                )
              : Icon(
                  store.automatic ? AppIcons.copy : AppIcons.exchange,
                  size: 18,
                  color: store.error != null ? scheme.error : null,
                ),
        ),
      );
    },
  );
}

class ExchangeButton extends StatelessWidget {
  const ExchangeButton({super.key, required this.store});
  final ExchangeStore store;
  @override
  Widget build(BuildContext context) => ListenableBuilder(
    listenable: store,
    builder: (context, _) {
      final l = context.l10n;
      return Padding(
        padding: const EdgeInsets.symmetric(vertical: 8),
        child: Wrap(
          crossAxisAlignment: WrapCrossAlignment.center,
          spacing: 12,
          children: [
            OutlinedButton.icon(
              onPressed: () => showExchange(context, store),
              icon: Badge.count(
                count: store.unread,
                isLabelVisible: store.unread > 0,
                child: const Icon(AppIcons.exchange, size: 18),
              ),
              label: Text(l.exchangeTitle),
            ),
            if (store.ssh)
              TextButton.icon(
                onPressed: () => showExchange(context, store, ssh: true),
                icon: const Icon(AppIcons.key, size: 16),
                label: const Text('SSH'),
              ),
            if (store.active)
              Text(
                store.automatic ? l.exchangeAutoOn : l.exchangeAvailable,
                style: TextStyle(color: Theme.of(context).colorScheme.primary),
              ),
          ],
        ),
      );
    },
  );
}

class _Panel extends StatefulWidget {
  const _Panel(this.store, this.openSsh);
  final ExchangeStore store;
  final bool openSsh;
  @override
  State<_Panel> createState() => _PanelState();
}

class _PanelState extends State<_Panel> {
  final _message = TextEditingController();
  ExchangeStore get s => widget.store;
  bool _ssh = true;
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

  String _sender(BuildContext context, SharedEntry item) =>
      switch (item['sender']) {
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
        backgroundColor: Theme.of(context).colorScheme.surface.withAlpha(255),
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
          width: 610,
          height: s.active || (s.host && !mobile) ? 650 : 400,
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
    // Allow four rows of controls and eight lines of scaled text for the
    // status, error, file name and conversation.
    final line = MediaQuery.textScalerOf(context).scale(18);
    final compact = height < 4 * kToolbarHeight + 8 * line;
    final composing = s.active && compact && keyboard;
    final showHeader = !composing || height >= 3 * kToolbarHeight;
    final canLeave = s.host || s.computerName != null;
    final status = s.automatic ? l.exchangeAutoOn : l.exchangeReady;
    return Padding(
      padding: compact
          ? const EdgeInsets.symmetric(horizontal: 10, vertical: 4)
          : const EdgeInsets.fromLTRB(18, 12, 18, 16),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          if (showHeader)
            Row(
              children: [
                if (compact && !composing && s.transferring)
                  _cancel(context)
                else
                  Icon(
                    s.automatic && compact ? AppIcons.copy : AppIcons.exchange,
                    color: scheme.primary,
                    semanticLabel: s.active && compact ? status : null,
                  ),
                const SizedBox(width: 12),
                Expanded(
                  child: Text(
                    [l.exchangeTitle, ?s.computerName].join(' · '),
                    style: Theme.of(context).textTheme.titleLarge,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                  ),
                ),
                if (compact && s.active && canLeave)
                  _leave(context, compact: true),
                IconButton(
                  onPressed: () => Navigator.pop(context),
                  tooltip: l.close,
                  icon: const Icon(AppIcons.close),
                ),
              ],
            ),
          if (s.error case final error? when showHeader)
            Tooltip(
              message: error,
              child: Text(
                error,
                style: TextStyle(color: scheme.error),
                maxLines: compact ? 1 : 2,
                overflow: TextOverflow.ellipsis,
              ),
            ),
          if (s.busy || s.choosingFile && !s.transferring)
            const LinearProgressIndicator(minHeight: 2),
          if (!s.active)
            Expanded(child: _setup(context))
          else ...[
            if (!compact) ...[
              Text(
                status,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
                style: Theme.of(context).textTheme.bodySmall?.copyWith(
                  color: s.automatic ? scheme.primary : scheme.onSurfaceVariant,
                ),
              ),
              const SizedBox(height: 8),
            ],
            // Keep the focused field mounted when the header disappears.
            Expanded(
              key: ValueKey(s.session),
              child: _tabs(context, composing: composing),
            ),
            if (s.transferring && !compact)
              Row(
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
                        ),
                        LinearProgressIndicator(value: s.progress),
                      ],
                    ),
                  ),
                  TextButton(onPressed: s.cancel, child: Text(l.cancel)),
                ],
              ),
            if (!compact && canLeave)
              Row(
                children: [
                  if (s.host && s.ssh) const Text('SSH · 22'),
                  Expanded(
                    child: Align(
                      alignment: AlignmentDirectional.centerEnd,
                      child: _leave(context, compact: false),
                    ),
                  ),
                ],
              ),
          ],
        ],
      ),
    );
  }

  Widget _tabs(BuildContext context, {required bool composing}) {
    final l = context.l10n;
    final ssh = (s.ssh || widget.openSsh) && (!mobile || !s.host);
    return DefaultTabController(
      length: ssh ? 4 : 3,
      initialIndex: ssh && widget.openSsh ? 3 : 0,
      child: Column(
        children: [
          if (!composing)
            TabBar(
              isScrollable: true,
              tabAlignment: TabAlignment.start,
              labelPadding: const EdgeInsets.symmetric(horizontal: 12),
              onTap: (_) => FocusScope.of(context).unfocus(),
              tabs: [
                Tab(text: l.exchangeMessages),
                Tab(text: '${l.exchangeFiles}  ${s.files.length}'),
                Tab(text: l.exchangeClipboard),
                if (ssh) const Tab(text: 'SSH'),
              ],
            ),
          Expanded(
            child: TabBarView(
              physics: composing ? const NeverScrollableScrollPhysics() : null,
              children: [
                LayoutBuilder(
                  builder: (context, constraints) =>
                      _chat(context, constraints, composing: composing),
                ),
                _files(context),
                _clipboard(context),
                if (ssh)
                  if (!s.ssh)
                    ListView(
                      padding: const EdgeInsets.symmetric(vertical: 16),
                      children: [Text(l.sshDisabled)],
                    )
                  else if (s.host)
                    ListView(
                      padding: const EdgeInsets.symmetric(vertical: 16),
                      children: [HostSshSetup(store: s)],
                    )
                  else
                    SshConnectionPanel(store: s),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Widget _leave(BuildContext context, {required bool compact}) {
    final l = context.l10n;
    final label = s.host ? l.exchangeDisable : l.viewerDisconnect;
    final icon = Icon(
      s.host ? AppIcons.stop : AppIcons.disconnect,
      size: compact ? 20 : 16,
    );
    final onPressed = s.host
        ? task(s.disable)
        : () {
            s.reset();
            Navigator.pop(context);
          };
    return compact
        ? IconButton(onPressed: onPressed, tooltip: label, icon: icon)
        : TextButton.icon(onPressed: onPressed, icon: icon, label: Text(label));
  }

  Widget _cancel(BuildContext context) => IconButton(
    onPressed: s.cancel,
    tooltip: [context.l10n.cancel, ?s.transferName].join(' · '),
    icon: Stack(
      alignment: Alignment.center,
      children: [
        SizedBox.square(
          dimension: 24,
          child: CircularProgressIndicator(value: s.progress, strokeWidth: 2),
        ),
        const Icon(AppIcons.close, size: 16),
      ],
    ),
  );

  Widget _setup(BuildContext context) {
    final l = context.l10n;
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Expanded(
          child: ListView(
            padding: const EdgeInsets.only(top: 18),
            children: [
              Text(
                s.host
                    ? l.exchangeAbout
                    : widget.openSsh
                    ? l.sshDisabled
                    : l.exchangeOff,
              ),
              const SizedBox(height: 16),
              if (s.host && !mobile)
                SwitchListTile.adaptive(
                  contentPadding: EdgeInsets.zero,
                  title: Text(l.exchangeAllowSsh),
                  subtitle: Text(l.exchangeSshHost),
                  value: _ssh,
                  onChanged: (value) => setState(() => _ssh = value),
                ),
              if (s.host && !mobile && _ssh) HostSshSetup(store: s),
            ],
          ),
        ),
        const SizedBox(height: 12),
        FilledButton.icon(
          onPressed: task(
            s.host
                ? () => s.enable(allowSsh: _ssh)
                : () => s.refresh(initial: true),
          ),
          icon: Icon(s.host ? AppIcons.share : AppIcons.refresh, size: 18),
          label: Text(s.host ? l.exchangeEnable : l.retry),
        ),
      ],
    );
  }

  Widget _chat(
    BuildContext context,
    BoxConstraints bounds, {
    required bool composing,
  }) {
    final l = context.l10n;
    final send = task(() async {
      final text = _message.text;
      await s.message(text);
      if (mounted && text == _message.text) _message.clear();
    });
    return Column(
      children: [
        Expanded(child: LayoutBuilder(builder: _history)),
        ConstrainedBox(
          constraints: bounds.loosen(),
          child: Row(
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
              if (composing && s.transferring)
                _cancel(context)
              else
                IconButton(
                  onPressed: fileTask(_upload),
                  icon: const Icon(AppIcons.attach),
                  tooltip: l.exchangeUpload,
                ),
              Expanded(
                child: TextField(
                  controller: _message,
                  textAlignVertical: TextAlignVertical.center,
                  textInputAction: TextInputAction.send,
                  onSubmitted: (_) => send?.call(),
                  decoration: InputDecoration(
                    hintText: l.exchangeMessageHint,
                    border: const OutlineInputBorder(),
                    contentPadding: composing
                        ? const EdgeInsets.symmetric(
                            horizontal: 12,
                            vertical: 10,
                          )
                        : null,
                    isDense: true,
                  ),
                ),
              ),
              IconButton(
                onPressed: send,
                tooltip: l.exchangeSend,
                icon: const Icon(AppIcons.send),
              ),
            ],
          ),
        ),
      ],
    );
  }

  Widget _history(BuildContext context, BoxConstraints space) {
    final entries = s.messages;
    final line = MediaQuery.textScalerOf(context).scale(20);
    if (space.maxHeight < line) return const SizedBox.shrink();
    final inline = space.maxHeight < 2 * line + 32;
    if (entries.isEmpty) {
      return Center(child: Text(context.l10n.exchangeNoMessages));
    }
    final scheme = Theme.of(context).colorScheme;
    return ListView.builder(
      reverse: true,
      padding: EdgeInsets.symmetric(vertical: space.maxHeight < 160 ? 2 : 12),
      keyboardDismissBehavior: ScrollViewKeyboardDismissBehavior.onDrag,
      itemCount: entries.length,
      itemBuilder: (context, i) {
        final entry = entries[entries.length - 1 - i];
        final sender = Text(
          _sender(context, entry),
          style: Theme.of(
            context,
          ).textTheme.labelSmall?.copyWith(color: scheme.primary),
        );
        final message = SelectableText(entry['text'] as String);
        if (inline) {
          return Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              sender,
              const SizedBox(width: 8),
              Expanded(child: message),
            ],
          );
        }
        final outgoing = (entry['sender'] == 'host') == s.host;
        return Align(
          alignment: outgoing
              ? AlignmentDirectional.centerEnd
              : AlignmentDirectional.centerStart,
          child: Container(
            constraints: const BoxConstraints(maxWidth: 450),
            margin: const EdgeInsets.symmetric(vertical: 4),
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 9),
            decoration: BoxDecoration(
              color: outgoing
                  ? scheme.primaryContainer
                  : scheme.surfaceContainerHighest,
              borderRadius: BorderRadius.circular(14),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [sender, const SizedBox(height: 3), message],
            ),
          ),
        );
      },
    );
  }

  Widget _files(BuildContext context) {
    final l = context.l10n;
    final files = s.files;
    return CustomScrollView(
      slivers: [
        SliverList.list(
          children: [
            const SizedBox(height: 14),
            FilledButton.tonalIcon(
              onPressed: fileTask(_upload),
              icon: const Icon(AppIcons.export, size: 18),
              label: Text(l.exchangeUpload),
            ),
            const SizedBox(height: 8),
            Text(
              l.exchangeLimits,
              style: Theme.of(context).textTheme.bodySmall,
            ),
            if (files.isEmpty)
              Padding(
                padding: const EdgeInsets.symmetric(vertical: 48),
                child: Center(child: Text(l.exchangeNoFiles)),
              ),
          ],
        ),
        SliverList.builder(
          itemCount: files.length,
          itemBuilder: (context, i) {
            final file = files[files.length - i - 1];
            return ListTile(
              contentPadding: EdgeInsets.zero,
              title: Text(
                file['name'] as String,
                maxLines: 2,
                overflow: TextOverflow.ellipsis,
              ),
              subtitle: Text(
                '${_sender(context, file)}  ·  ${_size(file['size'] as int)}  ·  SHA-256 ${(file['sha256'] as String).substring(0, 8)}…',
              ),
              trailing: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  if (!Platform.isIOS)
                    IconButton(
                      tooltip: l.save,
                      onPressed: fileTask(() => _save(file)),
                      icon: const Icon(AppIcons.download),
                    ),
                  if (mobile)
                    IconButton(
                      tooltip: Platform.isAndroid
                          ? l.exchangeShareFile
                          : l.exchangeOpenFiles,
                      onPressed: fileTask(() => _save(file, share: true)),
                      icon: const Icon(AppIcons.share),
                    ),
                ],
              ),
            );
          },
        ),
      ],
    );
  }

  String _size(int size) {
    if (size < 1024) return '$size B';
    if (size < 1024 * 1024) return '${(size / 1024).toStringAsFixed(1)} KiB';
    return '${(size / 1024 / 1024).toStringAsFixed(1)} MiB';
  }

  Widget _clipboard(BuildContext context) {
    final l = context.l10n;
    final scheme = Theme.of(context).colorScheme;
    return ListView(
      padding: const EdgeInsets.only(top: 10),
      children: [
        SwitchListTile.adaptive(
          contentPadding: EdgeInsets.zero,
          value: s.automatic,
          title: Text(l.exchangeAuto),
          subtitle: Text(
            s.android != null
                ? l.exchangeAndroid
                : [
                    l.exchangeAutoAbout,
                    if (mobile) l.exchangeMobile,
                  ].join('\n'),
          ),
          onChanged: s.busy
              ? null
              : (value) {
                  if (value) {
                    unawaited(s.run(s.startAuto));
                  } else {
                    s.stopAuto();
                  }
                },
        ),
        if (s.android case final phone?) ...[
          Padding(
            padding: const EdgeInsets.symmetric(vertical: 6),
            child: Text(
              s.host ? l.exchangeAndroidHost : l.exchangeAndroidSend,
              style: Theme.of(
                context,
              ).textTheme.bodySmall?.copyWith(color: scheme.onSurfaceVariant),
            ),
          ),
          if (s.automatic)
            Align(
              alignment: AlignmentDirectional.centerStart,
              child: OutlinedButton.icon(
                onPressed: task(phone.addTile),
                icon: const Icon(AppIcons.add, size: 16),
                label: Text(l.exchangeAddTile),
              ),
            ),
        ],
        const SizedBox(height: 14),
        Container(
          padding: const EdgeInsets.all(14),
          decoration: BoxDecoration(
            color: scheme.surfaceContainerHighest,
            borderRadius: BorderRadius.circular(12),
          ),
          child: SelectableText(
            s.clipboard?['text'] as String? ?? l.exchangeNoClipboard,
            minLines: 1,
            maxLines: 7,
          ),
        ),
        const SizedBox(height: 14),
        Wrap(
          spacing: 8,
          runSpacing: 8,
          children: [
            FilledButton.tonalIcon(
              onPressed: task(s.sendClipboard),
              icon: const Icon(AppIcons.clipboard, size: 16),
              label: Text(l.exchangeSendClipboard),
            ),
            OutlinedButton.icon(
              onPressed: s.clipboard == null ? null : task(s.copyClipboard),
              icon: const Icon(AppIcons.copy, size: 16),
              label: Text(l.exchangeCopyClipboard),
            ),
            if (s.clipboard != null)
              TextButton(
                onPressed: task(s.clearClipboard),
                child: Text(l.exchangeClear),
              ),
          ],
        ),
      ],
    );
  }
}
