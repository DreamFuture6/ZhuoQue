use super::*;

#[test]
fn kvm_updates_share_the_hotkey_pipe() -> Result<()> {
    let (input, output) = io::pipe()?;
    send(&output, Reply::Kvm(kvm::State::default()))?;
    send(&output, Reply::Keys(vec![true]))?;
    drop(output);
    let mut replies = receive(input);
    assert!(matches!(replies.next(), Some(Reply::Kvm(_))));
    assert!(matches!(replies.next(), Some(Reply::Keys(keys)) if keys == [true]));
    Ok(())
}
