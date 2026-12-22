use rampe_ui::instance::{Claim, claim};
use std::{sync::mpsc, time::Duration};

struct Dir(std::path::PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn the_second_start_hands_over_its_link() {
    let dir = Dir(std::env::temp_dir().join(format!("rampe-instance-{}", std::process::id())));
    let Claim::First(first) = claim(&dir.0, "focus").unwrap() else {
        panic!("the directory was free");
    };
    let (send, receive) = mpsc::channel();
    first.listen(move |line| send.send(line).unwrap());
    for message in ["focus", "rampe://release/x"] {
        assert!(matches!(claim(&dir.0, message).unwrap(), Claim::Handed));
        assert_eq!(
            receive.recv_timeout(Duration::from_secs(5)).unwrap(),
            message
        );
    }
}
