use hbbs::jwt;

#[test]
fn test_generate_token() {
    std::env::set_var("RUSTDESK_API_JWT_KEY", "testjwt");
    let token = jwt::generate_token(1, 3600).unwrap();
    assert!(!token.is_empty(), "Generated token should not be empty");
}

#[test]
fn test_verify_token() {
    std::env::set_var("RUSTDESK_API_JWT_KEY", "testjwt");
    let token = jwt::generate_token(1, 3600).unwrap();
    assert!(jwt::verify_token(&token).is_ok());
    let expired = jwt::generate_token(1, -1).unwrap();
    assert!(jwt::verify_token(&expired).is_err());
}
