/// How one update operation is stopped: the user's Cancel reaches whatever
/// it is waiting on (a connection, a read, an unpacking process) at once,
/// until the operation passes the step that cannot be taken back.
library;

import 'dart:async';

/// The user cancelled a check or an update.
class UpdateCancelled implements Exception {
  const UpdateCancelled();

  @override
  String toString() => 'The update was cancelled';
}

/// One check or one update, as far as stopping it goes.
///
/// [cancel] runs every registered stop at once (closing a connection,
/// killing a process), and every later [check] throws [UpdateCancelled], so
/// the operation unwinds through its own clean-up. [commit] marks the point
/// of no return, such as starting an installer or the helper that swaps the
/// app once it quits: from there a cancel is refused, since stopping half way
/// would leave a broken install.
class UpdateCancel {
  UpdateCancel({this.onCommit});

  /// Told once, when the operation can no longer be cancelled.
  final void Function()? onCommit;

  bool _cancelled = false;
  bool _committed = false;
  final List<void Function()> _stops = [];

  bool get cancelled => _cancelled;

  /// Whether [cancel] would still stop the operation.
  bool get cancellable => !_cancelled && !_committed;

  /// Stop the operation; returns whether it was still cancellable.
  bool cancel() {
    if (!cancellable) return false;
    _cancelled = true;
    final stops = List.of(_stops);
    _stops.clear();
    for (final stop in stops) {
      try {
        stop();
      } catch (_) {
        // A stop that fails leaves the next check to end the operation.
      }
    }
    return true;
  }

  /// Throws [UpdateCancelled] once cancelled.
  void check() {
    if (_cancelled) throw const UpdateCancelled();
  }

  /// Run [stop] when cancelled, at once if it already is, until the returned
  /// function is called.
  void Function() onCancel(void Function() stop) {
    if (_cancelled) {
      stop();
      return () {};
    }
    _stops.add(stop);
    return () => _stops.remove(stop);
  }

  /// [future], or [UpdateCancelled] as soon as this is cancelled, whichever
  /// comes first: for a wait that a stop cannot reach, such as a connection
  /// still being made.
  Future<T> race<T>(Future<T> future) {
    if (_cancelled) {
      future.ignore();
      throw const UpdateCancelled();
    }
    final cancelled = Completer<T>();
    final release = onCancel(() {
      if (!cancelled.isCompleted) {
        cancelled.completeError(const UpdateCancelled());
      }
    });
    return Future.any([future, cancelled.future]).whenComplete(release);
  }

  /// Past this point the operation goes ahead: a last [check], then every
  /// later cancel is refused.
  void commit() {
    check();
    if (_committed) return;
    _committed = true;
    _stops.clear();
    onCommit?.call();
  }
}
