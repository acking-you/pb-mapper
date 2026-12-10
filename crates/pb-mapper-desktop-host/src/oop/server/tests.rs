use super::*;
use crate::Input;

#[test]
fn input_reaches_only_the_desktop_the_host_expected() {
    /// The bound desktop, which the test changes under the host.
    struct Bound {
        context: DesktopContext,
        injected: u32,
    }
    impl Backend for Bound {
        fn display(&mut self) -> Result<crate::Display> {
            Ok(self.context.display.clone())
        }
        fn context(&mut self) -> Result<DesktopContext> {
            Ok(self.context.clone())
        }
        fn capture(&mut self) -> Result<Vec<u8>> {
            Ok(vec![])
        }
        fn input(&mut self, _: &Input) -> Result<()> {
            self.injected += 1;
            Ok(())
        }
        fn release(&mut self) {}
    }
    let expected = DesktopContext {
        display: crate::Display {
            id: 1,
            name: "bound".into(),
            x: 0,
            y: 0,
            width: 64,
            height: 64,
        },
        generation: 1,
        desktop: crate::DesktopKind::Ordinary,
    };
    let mut backend = Bound {
        context: expected.clone(),
        injected: 0,
    };
    let mut state = ServeState::new(|_| None);
    let mut send = |backend: &mut Bound, next| {
        let request = Request::Input {
            expected: expected.clone(),
            sequence: next,
            input: Input::Move { x: 1, y: 1 },
        };
        serve(backend, request, &mut state).map(|(response, _)| response)
    };
    // The host keeps the desktop an answer reports, for its pointer.
    let response = send(&mut backend, 1).unwrap();
    assert_eq!(response.context, Some(expected.clone()));
    assert!(send(&mut backend, 1).is_err(), "a repeated sequence");
    // The same generation on a resized display is another desktop.
    backend.context.display.width = 32;
    assert!(send(&mut backend, 2).is_err());
    assert_eq!(backend.injected, 1);
}
